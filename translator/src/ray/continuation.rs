// SPDX-License-Identifier: MIT
//! The register bank is imported once at entry, before the first native label.
//! All writes preceding an ordinary or fault return are published in slot order.
//! Adapted from NativeFunctionState.cs and RayTracingDriver.cs in nxnative.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use super::*;
use anyhow::bail;

fn operand_id(value: V, ids: &mut HashMap<V, i32>, values: &mut Vec<V>) -> i32 {
    *ids.entry(value).or_insert_with(|| {
        let id = values.len() as i32;
        values.push(value);
        id
    })
}

/// Only expressions feeding dynamic constant indices need identities. Visit
/// them iteratively so even a very deep expression cannot exhaust the stack.
pub(crate) fn record_inputs(ctx: &mut Context, address: u64) -> Result<()> {
    // Allocate c3 and c0 after the first native function, before subsequent
    // functions request bindings. This order is part of resource reflection.
    let banks = [ctx.resources.constant(3), ctx.resources.constant(0)];
    let rt = ctx.rt.as_mut().context("Missing RT program")?;
    let ops = &ctx.ops;
    let mut reads = Vec::new();
    let mut ids = HashMap::new();
    let mut values = Vec::new();
    for inst in ops {
        for &src in &inst.src {
            if let V::Cbuf(slot, offset) = src {
                ensure!(
                    (0..32).contains(&slot) && (0..1 << 27).contains(&offset),
                    "Invalid RT constant operand."
                );
                reads.push([0, (slot << 27) | offset, -1, -1]);
            }
        }
        if inst.op == op::LOAD && inst.storage == storage::CONSTANT_BUFFER {
            reads.push(match *inst.src.as_slice() {
                [V::Const(binding), _, vector, lane] => [
                    1,
                    binding,
                    operand_id(vector, &mut ids, &mut values),
                    operand_id(lane, &mut ids, &mut values),
                ],
                _ => [-1, 0, -1, -1],
            });
        }
    }
    let mut defs = HashMap::new();
    if values.iter().any(|v| matches!(v, V::Local(_))) {
        for inst in ops {
            for &dest in &inst.dst {
                if matches!(dest, V::Local(_)) {
                    defs.insert(dest, inst);
                }
            }
        }
    }
    let mut nodes = Vec::with_capacity(values.len());
    while let Some(&v) = values.get(nodes.len()) {
        nodes.push(if let V::Const(value) = v {
            [1, value, -1, -1]
        } else if let Some(def) = defs.get(&v) {
            let mut source = |index: usize| {
                def.src
                    .get(index)
                    .map_or(-1, |&v| operand_id(v, &mut ids, &mut values))
            };
            [4, def.op, source(0), source(1)]
        } else {
            [0, 0, -1, -1]
        });
    }
    let config = [
        banks[0],
        banks[1],
        rt.core_offset,
        rt.descriptor_offset,
        rt.rodata_base,
        rt.rodata_targets,
    ];
    let (_, mask) = rt
        .slots
        .range_mut(..=address)
        .next_back()
        .context("Missing RT code module")?;
    ray_driver::inputs(config, &reads, &nodes, mask)
        .map_err(|msg| anyhow!("InvalidOperationException: {}", msg.to_string_lossy()))
}

fn validate_operations(code: &[Inst], any_hit: bool) -> Result<()> {
    let effect = |kind| {
        move |&v: &V| match v {
            V::Reg(index, bank) => Some([kind, index | (bank << 24)]),
            _ => None,
        }
    };
    let rows = code.iter().flat_map(|inst| {
        std::iter::once([0, inst.op])
            .chain(inst.src.iter().filter_map(effect(1)))
            .chain(inst.dst.iter().filter_map(effect(2)))
    });
    let lo = if any_hit { 6 } else { 4 };
    match ray_control::operations(rows, any_hit) {
        0 => Ok(()),
        1 => bail!(
            "InvalidOperationException: RT native entries require proved driver returns and direct CFG transfers."
        ),
        2 => bail!(
            "InvalidOperationException: An RT native entry reads driver RPC R{lo}:R{} as data.",
            lo + 1
        ),
        3 => bail!(
            "InvalidOperationException: An RT native entry overwrites driver RPC R{lo}:R{}.",
            lo + 1
        ),
        _ => bail!("Invalid RT operation input."),
    }
}

fn slot(v: V) -> Result<Option<i32>> {
    let V::Reg(index, kind) = v else {
        return Ok(None);
    };
    Ok(Some(match (kind, index) {
        (1, 0..=254) => index,
        (2, 0..=6) => index + 255,
        (0, 0..=3) => index + 262,
        (3, 0..=62) => index + 266,
        (4, 0..=6) => index + 329,
        (5, _) => return Ok(None), // Block-local shadow writes never escape.
        _ => bail!("Unsupported native register {kind}:{index}."),
    }))
}

fn register(slot: i32) -> V {
    match slot {
        0..=254 => V::Reg(slot, 1),
        255..=261 => V::Reg(slot - 255, 2),
        262..=265 => V::Reg(slot - 262, 0),
        266..=328 => V::Reg(slot - 266, 3),
        _ => V::Reg(slot - 329, 4),
    }
}

/// A fixed-size register set uses six machine words. Walk set bits in
/// architectural order so sparse native exports do not allocate tree nodes.
#[derive(Default)]
struct Registers([u64; (WORDS as usize).div_ceil(64)]);

impl Registers {
    fn insert(&mut self, slot: i32) {
        self.0[slot as usize / 64] |= 1u64 << (slot & 63);
    }

    fn slots(&self) -> impl Iterator<Item = i32> {
        self.0.iter().enumerate().flat_map(|(index, &bits)| {
            let mut mask = bits;
            std::iter::from_fn(move || {
                if mask == 0 {
                    return None;
                }
                let bit = mask.trailing_zeros();
                mask &= mask - 1;
                Some(index as i32 * 64 + bit as i32)
            })
        })
    }
}

fn flush(ctx: &mut Context, state: i32, written: &Registers) {
    for slot in written.slots() {
        ctx.store(
            storage::LOCAL_MEMORY,
            [V::Const(state), V::Const(slot), register(slot)],
        );
    }
}

fn native(
    ctx: &mut Context,
    code: Vec<Inst>,
    bank: Bank,
    local_bytes: i32,
    complete: bool,
) -> Result<Vec<Inst>> {
    ensure!(
        bank.local >= 0
            && bank.fault >= 0
            && bank.local != bank.fault
            && local_bytes > 0
            && local_bytes % 4 == 0,
        "Native local memory needs a distinct fault word and a bounded, positively biased arena."
    );
    // Closest-hit provenance consumes a complete entry snapshot, including
    // unused import slots. Other functions need just the registers mentioned
    // by the body. Import destinations too: a predicated write or fault exit
    // can publish the original value without ever executing the write.
    let mut imports = Registers::default();
    let mut written = Registers::default();
    if complete {
        for word in 0..WORDS {
            imports.insert(word);
        }
    }
    for inst in &code {
        for &v in &inst.src {
            if let Some(id) = slot(v)? {
                imports.insert(id);
            }
        }
        for &v in &inst.dst {
            if let Some(id) = slot(v)? {
                written.insert(id);
                imports.insert(id);
            }
        }
    }
    ensure!(ctx.ops.is_empty(), "Undrained RT replay operations.");
    ctx.ops.reserve(
        code.len()
            + imports
                .0
                .iter()
                .map(|v| v.count_ones() as usize)
                .sum::<usize>(),
    );
    for word in imports.slots() {
        let mut import = Inst::new(
            op::LOAD,
            [register(word)],
            [V::Const(bank.state), V::Const(word)],
        );
        import.storage = storage::LOCAL_MEMORY;
        ctx.push(import);
    }
    for mut inst in code {
        if inst.storage == storage::LOCAL_MEMORY && inst.src.first() == Some(&V::Const(bank.local))
        {
            ensure!(
                matches!((inst.op, inst.src.len()), (op::LOAD, 2) | (op::STORE, 3)),
                "Unsupported native local-memory operation."
            );
            // Addresses are word indices at this point. The unsigned comparison
            // also rejects addresses below the logical base after subtraction.
            let relative = ctx.add(op::ADD, [inst.src[1], V::Const(-(BIAS / 4))]);
            let valid = ctx.label();
            let test = ctx.add(op::COMPARE_LESS_U32, [relative, V::Const(local_bytes / 4)]);
            ctx.write(op::BRANCH_IF_TRUE, [valid], [test]);
            ctx.store(
                storage::LOCAL_MEMORY,
                [V::Const(bank.fault), V::Const(0), V::Const(1)],
            );
            flush(ctx, bank.state, &written);
            ctx.write(op::RETURN, [], []);
            ctx.write(op::MARK_LABEL, [valid], []);
            inst.src[1] = relative;
        }
        if inst.op == op::RETURN {
            ensure!(
                inst.dst.is_empty() && inst.src.is_empty(),
                "Native returns cannot have C ABI values."
            );
            flush(ctx, bank.state, &written);
        }
        ctx.push(inst);
    }
    Ok(std::mem::take(&mut ctx.ops))
}

pub(crate) fn lower(ctx: &mut Context, decoded: &Decoded) -> Result<()> {
    let rt = ctx.rt.as_ref().context("Missing RT program")?;
    let bank = rt.bank()?;
    let length = rt.local_bytes;
    let mut roles = vec![(false, false); rt.entries.len()];
    for (entry, id) in rt.functions() {
        let complete = entry.stage == CLOSEST_HIT
            || (entry.stage == RAY_GENERATION && entry.owner != entry.id);
        roles[id - 1] = (entry.stage == ANY_HIT, complete);
    }
    ensure!(
        decoded.functions.len() == roles.len() && ctx.functions.len() >= roles.len(),
        "Incomplete RT function table."
    );
    for (index, (any_hit, complete)) in roles.into_iter().enumerate() {
        let function = &mut ctx.functions[index];
        ensure!(
            function.id == (index + 1) as i32,
            "Invalid RT function ID order."
        );
        let ops = std::mem::take(&mut function.ops);
        validate_operations(&ops, any_hit)?;
        ctx.functions[index].ops = native(ctx, ops, bank, length, complete)?;
    }
    let driver = scheduler::driver(ctx)?;
    ctx.functions.insert(0, driver);
    Ok(())
}
