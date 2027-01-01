// SPDX-License-Identifier: MIT
//! Ampere ray programs, continuation state and typed runtime resources.
//! Adapted from nxnative's Program.cs and Ryujinx.Graphics.Shader/Translation/
//! RayTracing{Program,ControlFlow,Driver,Surfaces}.cs and NativeFunctionState.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

mod continuation;
mod hit_context;
mod scheduler;
#[cfg(test)]
mod tests;

use crate::decode_native::{Decoded, Op};
use crate::ir::{Context, Function, Inst, V, op, storage};
use crate::ray_control::{self, Event};
use crate::ray_driver::{self, Entry, Module, Move};
use anyhow::{Context as _, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

pub(crate) use continuation::{lower, record_inputs};
pub(crate) use hit_context::hit;
pub(crate) use scheduler::emit;

const BIAS: i32 = 0x10000;
const WORDS: i32 = 336;
const RAY_GENERATION: i32 = 0;
const CLOSEST_HIT: i32 = 7;
const ANY_HIT: i32 = 5;
const IMAGE_CLASS_BASE: i32 = 16;
const IMAGE_CLASS_COUNT: i32 = 8;
const PARAMETERS: i32 = 2;

#[derive(Clone, Copy, Debug)]
enum Source {
    Logical(i32),
    Parameter(i32),
}

#[derive(Clone, Copy, Debug)]
struct Bank {
    local: i32,
    state: i32,
    hit: i32,
    fault: i32,
}

/// Job metadata has already been checked against the module boundaries and
/// the driver ABI. MOV templates are interpreted on replay without modifying
/// the input image. Entry addresses retain the caller's discovery order.
#[derive(Clone, Debug)]
pub(crate) struct Program {
    pub(crate) addresses: Vec<u64>,
    pub(crate) local_bytes: i32,
    pub(crate) parameter_words: i32,
    entries: Vec<Entry>,
    function_ids: Vec<usize>,
    modules: Vec<Module>,
    moves: HashMap<u64, (u64, Source)>,
    slots: BTreeMap<u64, u32>,
    bank: Option<Bank>,
    core_offset: i32,
    descriptor_offset: i32,
    rodata_base: i32,
    rodata_targets: i32,
    continuation_bytes: i32,
    native_stack_bytes: i32,
}

fn field(row: &Value, name: &str) -> Result<i32> {
    crate::cli::integer(&row[name])
}

fn address(row: &Value, name: &str) -> Result<u64> {
    row[name]
        .as_u64()
        .ok_or_else(|| crate::cli::conversion_error(&row[name], "UInt64"))
}

fn rows<'a>(spec: &'a Value, name: &str, optional: bool) -> Result<&'a [Value]> {
    if optional && spec[name].is_null() {
        return Ok(&[]);
    }
    spec[name].as_array().map(Vec::as_slice).ok_or_else(|| {
        if spec[name].is_null() {
            crate::cli::conversion_error(&spec[name], "Array")
        } else {
            anyhow!("InvalidOperationException: The node must be of type 'JsonArray'.")
        }
    })
}

fn moves(spec: &Value, table: &str, target: &str) -> Result<Vec<Move>> {
    rows(spec, table, table == "rodata_moves")?
        .iter()
        .map(|row| {
            Ok(Move {
                address: address(row, "address")?,
                low: address(row, "template")?,
                target: field(row, target)?,
            })
        })
        .collect()
}

impl Program {
    pub(crate) fn parse(job: &Value) -> Result<Option<Self>> {
        let spec = &job["rt"];
        if spec.is_null() {
            return Ok(None);
        }
        let entries = rows(spec, "entries", false)?
            .iter()
            .map(|row| {
                Ok(Entry {
                    address: address(row, "address")?,
                    id: field(row, "id")?,
                    owner: field(row, "owner")?,
                    stage: field(row, "kind")?,
                    frame: field(row, "frame")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut modules = rows(spec, "modules", false)?
            .iter()
            .map(|row| {
                Ok(Module {
                    address: address(row, "address")?,
                    length: field(row, "length")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let logical = moves(spec, "moves", "id")?;
        let rodata = moves(spec, "rodata_moves", "target")?;
        let core_offset = field(spec, "core_offset")?;
        let descriptor_offset = field(spec, "descriptor_offset")?;
        let stack = if spec["native_stack_bytes"].is_null() {
            0
        } else {
            field(spec, "native_stack_bytes")?
        };
        let rodata_targets = i32::try_from(rows(spec, "rodata_targets", true)?.len())?;
        let [
            rodata_base,
            parameter_words,
            continuation_bytes,
            native_stack_bytes,
            local_bytes,
        ] = ray_driver::layout(
            [core_offset, descriptor_offset, stack, rodata_targets, 0],
            &entries,
            &mut modules,
            Some(&logical),
            &rodata,
        )
        .map_err(|msg| anyhow!("ArgumentException: {}", msg.to_string_lossy()))?;
        ensure!(
            job["stage"] == "cs" && job["arch"] == "sm86" && entries.iter().any(|e| e.address == 0),
            "ArgumentException: Ray tracing requires an Ampere compute image, SPIR-V, flat global memory and an entry at address0."
        );
        let mut moves = HashMap::with_capacity(logical.len() + rodata.len());
        for m in logical {
            moves.insert(m.address, (m.low, Source::Logical(m.target)));
        }
        for (m, spec) in rodata.iter().zip(rows(spec, "rodata_moves", true)?) {
            let high = spec["high"]
                .as_bool()
                .ok_or_else(|| crate::cli::conversion_error(&spec["high"], "Boolean"))?;
            let word = rodata_base + m.target * 2 + i32::from(high);
            moves.insert(m.address, (m.low, Source::Parameter(word)));
        }
        // Native function IDs follow address order. Keep the original
        // order for discovery and dispatch. ID zero belongs to the driver.
        let mut order: Vec<_> = (0..entries.len()).collect();
        order.sort_unstable_by_key(|&index| entries[index].address);
        let mut function_ids = vec![0; order.len()];
        for (id, index) in (1..).zip(order) {
            function_ids[index] = id;
        }
        Ok(Some(Self {
            function_ids,
            addresses: entries.iter().map(|e| e.address).collect(),
            slots: modules.iter().map(|m| (m.address, 0)).collect(),
            modules,
            entries,
            moves,
            bank: None,
            core_offset,
            descriptor_offset,
            rodata_base,
            rodata_targets,
            parameter_words,
            continuation_bytes,
            native_stack_bytes,
            local_bytes,
        }))
    }

    pub(crate) fn metadata(&self, job: &Value) -> Value {
        let slots: BTreeMap<_, _> = self
            .slots
            .iter()
            .map(|(&address, &mask)| {
                (
                    address.to_string(),
                    (0..32).filter(|i| mask & (1 << i) != 0).collect::<Vec<_>>(),
                )
            })
            .collect();
        json!({
            "version": 1, "scene_binding": 1, "parameters_binding": PARAMETERS,
            "errors_binding": 3, "instance_sbt_binding": 4,
            "parameter_words": self.parameter_words,
            "image_class_base": IMAGE_CLASS_BASE, "membership_base": IMAGE_CLASS_BASE + IMAGE_CLASS_COUNT,
            "rodata_base": self.rodata_base, "rodata_targets": self.rodata_targets,
            "local_bytes": self.local_bytes, "local_bias": BIAS,
            "native_stack_bytes": self.native_stack_bytes,
            "vft_dispatch": self.entries.len() > 16,
            "core_offset": self.core_offset, "descriptor_offset": self.descriptor_offset,
            "entries": job["rt"]["entries"], "as_slots_by_module": slots,
        })
    }

    fn bank(&self) -> Result<Bank> {
        self.bank.context("Missing RT continuation resources")
    }

    fn functions(&self) -> impl Iterator<Item = (&Entry, usize)> {
        self.entries.iter().zip(self.function_ids.iter().copied())
    }

    fn validate(&self, decoded: &Decoded) -> Result<()> {
        let modules: Vec<_> = self
            .modules
            .iter()
            .map(|m| event(0, 0, m.address, m.length as u64, 0))
            .collect();
        let entries: Vec<_> = self
            .entries
            .iter()
            .map(|e| event(1, e.stage, e.address, 0, 0))
            .collect();
        let code = decoded.functions.iter().flat_map(|function| {
            let begin = event(2, 0, function.address, 0, 0);
            std::iter::once(begin).chain(function.blocks.iter().flat_map(block_events))
        });
        ray_control::verify(&modules, &entries, decoded.functions.len(), code).map_err(|error| {
            use ray_control::Error::*;
            let message = match error {
                Count => "Every declared RT entry must be decoded exactly once.",
                Helper => "An RT helper must remain inside its caller's control-flow graph.",
                Block => "An RT control-flow block escapes its native code module.",
                Instruction => "An RT instruction escapes its native code module.",
                Unsupported => "Unsupported instruction in an RT native entry.",
                Call => "RT calls require direct CALL.REL.NOINC with secondary predicate PT.",
                Return => "RT returns require RET.ABS.NODEC R4:R5 with zero offset and secondary predicate PT.",
                AnyReturn => "RT returns require RET.ABS.NODEC R6:R7 with zero offset and secondary predicate PT.",
                Direct => "Unsupported or overflowing RT direct branch.",
                Overflow => "An RT direct branch address overflows.",
                Alignment => "An RT direct branch target is unaligned.",
                BarrierMove => "RT entries do not support barrier/register BMOV state transfers.",
                Indirect => "RT entries do not support EXIT, discard or indirect transfers.",
                Transfer => "An RT direct transfer escapes its native code module.",
                Fallthrough => "An RT fallthrough escapes its native code module.",
                Input => "Invalid decoded RT input.",
            };
            anyhow!("InvalidOperationException: {message}")
        })
    }
}

fn event(kind: i32, flags: i32, address: u64, lo: u64, hi: u64) -> Event {
    Event {
        kind,
        flags,
        address,
        lo,
        hi,
    }
}

fn block_events(block: &crate::decode_native::Block) -> impl Iterator<Item = Event> {
    let begin = event(3, block.ops.len() as i32, block.address, block.end, 0);
    let instructions = block.ops.iter().map(|op| {
        let flags =
            i32::from(!op.ampere || op.name == 0) | (i32::from(op.props & (1 << 14) != 0) << 1);
        event(4, flags, op.pc, op.lo, op.hi)
    });
    let successors = block.successors.iter().map(|&to| event(5, 0, to, 0, 0));
    std::iter::once(begin).chain(instructions).chain(successors)
}

pub(crate) fn validate(ctx: &mut Context, decoded: &Decoded) -> Result<()> {
    let rt = ctx.rt.as_mut().context("Missing RT program")?;
    rt.validate(decoded)?;
    ctx.defs.lmem = rt.local_bytes;
    let local = ctx.resources.memory(0, rt.local_bytes);
    let [state, hit, fault] = ctx.resources.ray(rt.parameter_words);
    rt.bank = Some(Bank {
        local,
        state,
        hit,
        fault,
    });
    Ok(())
}

fn parameter(ctx: &mut Context, word: i32) -> V {
    ctx.load(
        storage::CONSTANT_BUFFER,
        [
            V::Const(PARAMETERS),
            V::Const(0),
            V::Const(word / 4),
            V::Const(word & 3),
        ],
    )
}

pub(crate) fn relocate(ctx: &mut Context, op: &Op) -> Result<Option<V>> {
    let Some(&(template, source)) = ctx.rt.as_ref().and_then(|rt| rt.moves.get(&op.pc)) else {
        return Ok(None);
    };
    ensure!(
        template == op.lo,
        "{} MOV template differs from metadata plan",
        match source {
            Source::Logical(_) => "logical-ID",
            Source::Parameter(_) => "rodata",
        }
    );
    Ok(Some(match source {
        Source::Logical(id) => V::Const(id),
        Source::Parameter(word) => parameter(ctx, word),
    }))
}

/// Select exactly one Metal component class at dispatch time. An unbound
/// class reports a continuation fault and returns without touching the image.
pub(crate) fn formatted_store(
    ctx: &mut Context,
    handle: i32,
    bank: i32,
    mut store: impl FnMut(&mut Context, i32) -> Result<()>,
) -> Result<()> {
    let rt = ctx
        .rt
        .as_ref()
        .context("RT formatted surface dispatch requires a ray-tracing program.")?;
    let offset = i64::from(handle) * 4 - i64::from(rt.descriptor_offset) - 0x550;
    ensure!(
        bank == 3 && (0..i64::from(IMAGE_CLASS_COUNT) * 8).contains(&offset) && offset % 8 == 0,
        "RT formatted image store does not name a supported descriptor image slot."
    );
    let fault = rt.bank()?.fault;
    let class = parameter(ctx, IMAGE_CLASS_BASE + (offset / 8) as i32);
    let labels = [ctx.label(), ctx.label(), ctx.label()];
    let done = ctx.label();
    for (kind, label) in labels.into_iter().enumerate() {
        let yes = ctx.add(op::COMPARE_EQUAL, [class, V::Const(kind as i32)]);
        ctx.write(op::BRANCH_IF_TRUE, [label], [yes]);
    }
    ctx.store(
        storage::LOCAL_MEMORY,
        [V::Const(fault), V::Const(0), V::Const(1)],
    );
    ctx.write(op::RETURN, [], []);
    // TextureFormat.R32G32B32A32{Float, Sint, Uint}.
    for (label, format) in labels.into_iter().zip([34, 36, 35]) {
        ctx.write(op::MARK_LABEL, [label], []);
        store(ctx, format)?;
        ctx.write(op::BRANCH, [done], []);
    }
    ctx.write(op::MARK_LABEL, [done], []);
    Ok(())
}
