// SPDX-License-Identifier: MIT
//! GlobalToStorage helper generation from Ryujinx.Graphics.Shader (MIT).
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;
use std::fmt::Write as _;

pub(super) fn opcode(op: i32) -> &'static str {
    match op {
        3 => "AtomicAdd",
        4 => "AtomicAnd",
        5 => "AtomicCompareAndSwap",
        6 => "AtomicMinS32",
        7 => "AtomicMinU32",
        8 => "AtomicMaxS32",
        9 => "AtomicMaxU32",
        10 => "AtomicOr",
        11 => "AtomicSwap",
        12 => "AtomicXor",
        op::LOAD => "Load",
        op::STORE => "Store",
        _ => "Unknown",
    }
}

fn suffix(kind: i32) -> &'static str {
    match kind {
        kind::GLOBAL_MEMORY_S8 => "S8",
        kind::GLOBAL_MEMORY_S16 => "S16",
        kind::GLOBAL_MEMORY_U8 => "U8",
        kind::GLOBAL_MEMORY_U16 => "U16",
        _ => "",
    }
}

fn name(op: &Inst, multi: bool) -> String {
    let mut name = String::from(opcode(op.op));
    name.push_str(suffix(op.storage));
    if multi {
        name.push_str("Multi");
    }
    name
}

// The plan holds slot numbers rather than value objects. Each positive slot
// denotes a single local, including those assigned on multiple paths. Negative
// destinations are branch labels. Keep the same identities through the helper.
fn materialize(ctx: &mut Context, name: String, returns: bool, words: &[i32]) -> Function {
    let args = words[0];
    let mut slots = vec![V::Undef; 1 + words[1] as usize];
    for i in 0..args {
        slots[1 + i as usize] = V::Arg(i);
    }
    let mut ops = Vec::with_capacity(words.len() / 4);
    let mut plan = words[2..].iter().copied();
    while let Some(code) = plan.next() {
        let dest = plan.next().unwrap();
        let index = dest.unsigned_abs() as usize;
        match code {
            -1 => {
                slots[index] = V::Arg(plan.next().unwrap());
                continue;
            }
            -2 => {
                slots[index] = V::Cbuf(plan.next().unwrap(), plan.next().unwrap());
                continue;
            }
            _ => {}
        }
        let mut dst = Vec::new();
        if dest != 0 {
            let count = if code & (1 << 24) == 0 { 1 } else { 4 };
            dst.reserve_exact(count);
            for slot in &mut slots[index..index + count] {
                if *slot == V::Undef {
                    *slot = if dest < 0 { ctx.label() } else { ctx.local() };
                }
                dst.push(*slot);
            }
        }
        let n = ((code >> 16) & 255) as usize;
        let mut src = Vec::with_capacity(n);
        for _ in 0..n {
            let id = plan.next().unwrap();
            src.push(if id == 0 {
                V::Const(plan.next().unwrap())
            } else {
                slots[id as usize]
            });
        }
        let mut inst = Inst::new(code & 255, dst, src);
        inst.storage = code >> 8 & 255;
        // Atomics used only for their side effects still return an old value
        // internally. A void caller never consumes it.
        if inst.op == op::RETURN && !returns {
            inst.src.clear();
        }
        ops.push(inst);
    }
    Function {
        id: ctx.function_id(),
        args,
        name,
        returns,
        ops,
        ..Default::default()
    }
}

#[derive(Default)]
pub(super) struct Helpers {
    functions: HashMap<(String, bool), i32>,
}

impl Helpers {
    fn build(
        &mut self,
        ctx: &mut Context,
        name: String,
        returns: bool,
        plan: impl FnOnce() -> Option<Vec<i32>>,
    ) -> Result<i32> {
        let key = (name, returns);
        if let Some(&id) = self.functions.get(&key) {
            return Ok(id);
        }
        let words = plan().ok_or_else(|| anyhow!("Invalid global access helper {}", key.0))?;
        let function = materialize(ctx, key.0.clone(), returns, &words);
        let id = function.id;
        ctx.functions.push(function);
        self.functions.insert(key, id);
        Ok(id)
    }

    pub(super) fn typed(
        &mut self,
        ctx: &mut Context,
        op: &Inst,
        targets: &[Target],
        multi: bool,
        fallback: Option<i32>,
    ) -> Result<Option<i32>> {
        let returns = !op.dst.is_empty();
        let mut name = name(op, multi);
        let flags = gmem_access::SPIRV
            | (i32::from(multi) * gmem_access::MULTI)
            | (i32::from(returns) * gmem_access::RETURNS);
        let mut bindings = Vec::with_capacity(targets.len());
        for &Target { bank, word, handle } in targets {
            let Some(binding) = ctx.resources.storage(bank, word, op.op != op::LOAD) else {
                return Ok(None);
            };
            if op.coherent {
                ctx.resources.coherent(binding);
            }
            write!(name, "_c{bank}o{word}")?;
            if handle {
                name.push('h');
            }
            bindings.push([
                bank,
                word,
                i32::from(handle),
                binding,
                if multi { 16 } else { 0 },
            ]);
        }
        if fallback.is_some() {
            name.push_str("_raw");
        }
        self.build(ctx, name, returns, || {
            gmem_access::typed_storage(op.op, op.storage, flags, fallback, &bindings)
        })
        .map(Some)
    }

    fn find(&mut self, ctx: &mut Context, map: i32) -> Result<i32> {
        self.build(ctx, "dmsh_raw_find".into(), true, || {
            gmem::plan(gmem::Request {
                mode: gmem::FIND,
                map,
                lanes: 1,
                ..Default::default()
            })
        })
    }

    pub(super) fn base(
        &mut self,
        ctx: &mut Context,
        map: i32,
        invariant: bool,
        fast: bool,
    ) -> Result<i32> {
        let name = if invariant {
            "dmsh_raw_inv_base"
        } else if fast {
            "dmsh_raw_base_fast"
        } else {
            "dmsh_raw_base"
        };
        let find = self.find(ctx, map)?;
        let base = ctx.resources.cache(RAW_BASE, false);
        self.build(ctx, name.into(), true, || {
            gmem::plan(gmem::Request {
                mode: if invariant {
                    gmem::INVARIANT
                } else {
                    gmem::BASE
                },
                map,
                base,
                find,
                lanes: 1,
                flags: i32::from(fast) * gmem::FAST,
                ..Default::default()
            })
        })
    }

    pub(super) fn offset(
        &mut self,
        ctx: &mut Context,
        kind: i32,
        lanes: i32,
        guarded: bool,
    ) -> Result<i32> {
        let mut name = String::from("LoadRawOff");
        let mut vector = 0;
        if lanes > 1 {
            write!(name, "_v{lanes}")?;
            vector = ctx.resources.memory(RAW_VECTOR, 0);
        } else if kind != GLOBAL {
            write!(name, "_{}", suffix(kind).to_ascii_lowercase())?;
        }
        if guarded {
            name.push_str("_g");
        }
        self.build(ctx, name, true, || {
            gmem::plan(gmem::Request {
                mode: gmem::OFFSET,
                kind,
                lanes,
                vector,
                flags: i32::from(guarded) * gmem::GUARDED,
                ..Default::default()
            })
        })
    }

    pub(super) fn raw(
        &mut self,
        ctx: &mut Context,
        op: &Inst,
        lanes: i32,
        hoisted: bool,
        fast: bool,
    ) -> Result<Option<i32>> {
        if op.storage != GLOBAL && (3..=12).contains(&op.op) {
            ctx.note(format!("Global memory operation \"{}\" on a small integer traced to no storage buffer: not implemented.",opcode(op.op)));
            return Ok(None);
        }
        let Some(map) = map_binding(ctx) else {
            return Ok(None);
        };
        let log = if op.op == op::LOAD {
            0
        } else if let Some(id) = ctx.resources.storage(MAP_SLOT, 1, true) {
            id
        } else {
            return Ok(None);
        };
        let returns = !op.dst.is_empty();
        let mut name = name(op, true);
        name.push_str("Raw");
        if lanes > 1 {
            write!(name, "V{lanes}")?;
        }
        if fast {
            name.push('F');
        }
        if hoisted {
            name.push('H');
        }
        let flags = (i32::from(fast) * gmem::FAST)
            | (i32::from(hoisted) * gmem::HOISTED)
            | (i32::from(returns) * gmem::HAS_DEST);
        let find = self.find(ctx, map)?;
        let vector = if lanes > 1 && op.op == op::LOAD {
            ctx.resources.memory(RAW_VECTOR, 0)
        } else {
            0
        };
        self.build(ctx, name, returns, || {
            gmem::plan(gmem::Request {
                op: op.op,
                kind: op.storage,
                lanes,
                flags,
                map,
                log,
                find,
                vector,
                ..Default::default()
            })
        })
        .map(Some)
    }
}
