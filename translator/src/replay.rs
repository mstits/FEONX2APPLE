// SPDX-License-Identifier: MIT
//! Replay the Maxwell and Ampere operand plans into the translator's IR.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit*.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use crate::decode_native::{Decoded, Op};
use crate::ir::*;
use anyhow::{Result, anyhow, bail, ensure};

mod amp;
mod attr;
mod fp;
mod int;
mod mem;
pub(crate) mod tensor;
mod tex;

pub(crate) use attr::output_store;
pub(crate) use fp::{expand_deferred, same_float, unwrap_for_isnan};

type Ctx = Context;

pub(crate) fn prepare(ctx: &mut Context, decoded: &Decoded) -> Result<()> {
    if ctx.ampere {
        amp::prepare(ctx, decoded)?;
    }
    Ok(())
}

fn categorized(message: &str) -> bool {
    message
        .split_once(": ")
        .is_some_and(|(kind, _)| kind.ends_with("Exception"))
}

#[cold]
pub(crate) fn afail(op: &Op, what: impl std::fmt::Display) -> anyhow::Error {
    let what = what.to_string();
    if categorized(&what) {
        return anyhow!(what);
    }
    anyhow!(
        "NotSupportedException: Ampere {:03x} at 0x{:x}: {what} ({:016x}{:016x})",
        op.lo & 0xfff,
        op.pc,
        op.hi,
        op.lo
    )
}

// The CLI exposes the same error categories as the staged translator.
// Resource queries and control flow may already supply their category.
#[cold]
fn diagnostic(op: &Op, error: anyhow::Error) -> anyhow::Error {
    let message = error.to_string();
    if categorized(&message) {
        return error;
    }
    let category = match op.emitter {
        "EmitConversionPlan" => "ArgumentException",
        "Ipa" | "AIpa" => "InvalidOperationException",
        _ if message.starts_with("RT ") => "InvalidOperationException",
        "AtomCas" | "EmitSurfacePlan" => "NotSupportedException",
        _ if op.ampere => "NotSupportedException",
        _ => "InvalidOperationException",
    };
    anyhow!("{category}: {message}")
}

fn unsupported_name(op: &Op) -> &'static str {
    // These diagnostics distinguish the operand forms of the same opcode.
    match op.row {
        61 => "FchkR",
        62 => "FchkI",
        63 => "FchkC",
        129 => "IdpR",
        130 => "IdpC",
        136 => "ImadspR",
        137 => "ImadspI",
        138 => "ImadspC",
        139 => "ImadspRc",
        _ => op.name_str(),
    }
}

/// The control-flow emitter already handled predication, labels and branches.
/// A plan is a slice of the function-wide batch at the same instruction index.
pub(crate) fn emit(ctx: &mut Context, op: &Op, plan: &[i32]) -> Result<()> {
    match op.emitter {
        "EmitFloat" | "EmitComparison" | "EmitConversionPlan" => fp::emit(ctx, op, plan),
        "EmitMove" | "Fswzadd" | "EmitInteger" | "Mufu" | "EmitLongMove" | "RroR" | "RroI"
        | "RroC" | "Shfl" => int::emit(ctx, op, plan),
        "EmitAmpereAlu" | "AUnsupported" | "ANop" => amp::emit(ctx, op, plan),
        "Al2p" | "Ald" | "Ast" | "Atom" | "AtomCas" | "Atoms" | "Ipa" | "Isberd" | "Ldc"
        | "Ldg" | "Ldl" | "Lds" | "Red" | "Stg" | "Stl" | "Sts" | "AIpa" | "AReplayMemory"
        | "AMembar" | "AErrbar" | "ABar" | "AIsberd" | "AStageOut" | "ALepc" => {
            mem::emit(ctx, op, plan)
        }
        "OutR" | "OutI" | "OutC" | "AOut" => attr::emit(ctx, op, plan),
        "EmitSurfacePlan" | "EmitTexturePlan" | "AApplyTexture" | "AApplySurface" => {
            tex::emit(ctx, op, plan)
        }
        "AHmma" | "EmitTensor" | "ALdsm" | "AMovm" | "EmitAmpereTtu" => tensor::emit(ctx, op, plan),
        "UnsupportedMaxwell" => {
            ctx.note(format!(
                "Shader instruction {} is not implemented.",
                unsupported_name(op)
            ));
            Ok(())
        }
        // VOTE.VTG is deliberately silent upstream. RAM/SAM bracket a
        // sample-mask region that is transformed after instruction emission.
        "Nop" | "Votevtg" => Ok(()),
        "Ram" | "Sam" => {
            ctx.write(
                if op.emitter == "Ram" {
                    op::RAM
                } else {
                    op::SAM
                },
                [],
                [],
            );
            Ok(())
        }
        other => bail!("Unexpected shader emitter {other} at 0x{:x}", op.pc),
    }
    .map_err(|error| diagnostic(op, error))
}

#[cfg(test)]
mod tests;
