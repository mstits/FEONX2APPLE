// SPDX-License-Identifier: MIT
//! HelperFunctionManager from Ryujinx.Graphics.Shader/Translation.
//! Copyright (c) Ryujinx Team and Contributors, 2026 nxnative contributors.

use crate::ir::{Context, Function, Inst, V};
use anyhow::{Result, bail, ensure};

pub(super) const HMMA: i32 = 3;
pub(super) const FENCE: i32 = 4;
pub(super) const FENCE_NAME: &str = "dmsh_tg_fence";
pub(super) const MMA_INPUTS: usize = 19;

// Several names are also the marker used by the Metal source rewrites.
// For shuffles 'id' is the fixed hardware subgroup width. For shared
// memory helpers it is the memory ID, which can legitimately be zero.
fn name(kind: i32, id: i32) -> Result<String> {
    Ok(match kind {
        1 => "ConvertDoubleToFloat".into(),
        2 => "ConvertFloatToDouble".into(),
        HMMA => "dmsh_hmma16816_f16".into(),
        FENCE => FENCE_NAME.into(),
        5 => format!("SharedAtomicMax_{id}"),
        6 => format!("SharedAtomicMin_{id}"),
        7 => format!("dmsh_shared_store8_{id}"),
        8 => format!("dmsh_shared_store16_{id}"),
        9 => "Shuffle".into(),
        10 => "ShuffleDown".into(),
        11 => "ShuffleUp".into(),
        12 => "ShuffleXor".into(),
        13 => "TexelFetchScale".into(),
        14 => "TextureSizeUnscale".into(),
        _ => bail!("Invalid helper function kind {kind}"),
    })
}

/// Instantiate a helper once per translation. Input arguments precede
/// out parameters. A call's destinations, in order, are the return value
/// (if present) and then each out parameter.
pub(crate) fn helper(ctx: &mut Context, kind: i32, id: i32) -> Result<i32> {
    let name = name(kind, id)?;
    if let Some(f) = ctx.functions.iter().find(|f| f.name == name) {
        return Ok(f.id);
    }
    let mode = match kind {
        HMMA | 5..=8 => 1,
        9..=12 => 2,
        _ => 0,
    };
    let Some(words) = crate::helpers::build(mode, kind, ctx.defs.stage, id) else {
        bail!("Invalid helper function {name}");
    };
    let [inputs, outputs, returned, slots, count, body @ ..] = &words[..] else {
        bail!("Truncated helper function {name}");
    };
    ensure!(
        kind != HMMA || *inputs == MMA_INPUTS as i32,
        "Invalid tensor helper arity"
    );
    let mut values = vec![V::Undef; 1 + *slots as usize];
    for arg in 0..inputs + outputs {
        values[1 + arg as usize] = V::Arg(arg);
    }

    // Programs come exclusively from the typed Rust generators in helpers.rs.
    // Negative destination slots are labels. A negative source references
    // an argument directly. Zero introduces an immediate word.
    let mut ops = Vec::with_capacity(*count as usize);
    let mut words = body.iter().copied();
    for _ in 0..*count {
        let code = words.next().unwrap();
        let slot = words.next().unwrap();
        let mut src = Vec::with_capacity((code >> 20) as usize);
        for _ in 0..code >> 20 {
            src.push(match words.next().unwrap() {
                0 => V::Const(words.next().unwrap()),
                x if x < 0 => V::Arg(-x - 1),
                x => values[x as usize],
            });
        }
        let mut inst = Inst::new(code & 0x300ff, [], src);
        inst.storage = (code >> 8) & 255;
        inst.index = (code >> 18) & 1;
        if slot != 0 {
            let dest = &mut values[slot.unsigned_abs() as usize];
            if *dest == V::Undef {
                *dest = if slot < 0 { ctx.label() } else { ctx.local() };
            }
            inst.dst.push(*dest);
        }
        ops.push(inst);
    }
    ensure!(words.len() == 0, "Invalid extent of helper {name}");
    let id = ctx.function_id();
    ctx.functions.push(Function {
        id,
        name,
        args: *inputs,
        outputs: *outputs,
        returns: *returned != 0,
        ops,
    });
    Ok(id)
}
