// SPDX-License-Identifier: MIT
//! Resolve global-memory instructions to descriptors or physical pool accesses.
//! Adapted from Ryujinx.Graphics.Shader/Translation/Optimizations/
//! GlobalToStorage.cs and GlobalToStorage.UnifiedGmem.cs (MIT).
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

mod helper;
mod pointers;
mod schedule;
mod site;
mod trace;

use crate::{
    gmem, gmem_access, gmem_lower,
    ir::{Context, Function, Inst, V, op, storage as kind},
    opt::Graph,
};
use anyhow::{Result, anyhow, ensure};
use helper::{Helpers, opcode};
use pointers::Pointers;
use schedule::{Access, Invariant, Window};
use site::Site;
use std::collections::{BTreeMap, HashMap, HashSet};
use trace::{Target, Trace};

const PHI: i32 = -1;
const GLOBAL: i32 = kind::GLOBAL_MEMORY;
const MAP_SLOT: i32 = 255;
const RAW_BASE: i32 = 7;
const RAW_VECTOR: i32 = 8;

fn is_global(op: &Inst) -> bool {
    (GLOBAL..=kind::GLOBAL_MEMORY_U16).contains(&op.storage)
}

fn map_binding(ctx: &mut Context) -> Option<i32> {
    let binding = ctx.resources.storage(MAP_SLOT, 0, false)?;
    ctx.resources.physical_pointers = true;
    Some(binding)
}

// Leave original positions stable until all loop preheaders, vector groups
// and pointer sites have been resolved. Track definitions of new direct loads
// separately: a later raw access may derive its address from such a load.
#[derive(Default)]
struct Edits {
    before: BTreeMap<usize, Vec<Inst>>,
    remove: HashSet<usize>,
    definitions: HashMap<V, (usize, usize)>,
}

impl Edits {
    fn at(&mut self, pc: usize) -> &mut Vec<Inst> {
        self.before.entry(pc).or_default()
    }

    fn definition(&self, v: V) -> Option<&Inst> {
        let &(pc, index) = self.definitions.get(&v)?;
        self.before.get(&pc)?.get(index)
    }

    fn track(&mut self, pc: usize) {
        for (index, op) in self.before[&pc].iter().enumerate() {
            for &dest in &op.dst {
                self.definitions.insert(dest, (pc, index));
            }
        }
    }

    fn apply(self, code: Vec<Inst>) -> Vec<Inst> {
        let added: usize = self.before.values().map(Vec::len).sum();
        let mut result = Vec::with_capacity(code.len() + added - self.remove.len());
        let mut inserts = self.before.into_iter().peekable();
        for (pc, inst) in code.into_iter().enumerate() {
            if let Some((_, more)) = inserts.next_if(|(at, _)| *at == pc) {
                result.extend(more);
            }
            if !self.remove.contains(&pc) {
                result.push(inst);
            }
        }
        for (_, more) in inserts {
            result.extend(more);
        }
        result
    }
}

#[derive(Default)]
struct Hoists {
    header_at: usize,
    header: Option<[V; 10]>,
    invariant: HashMap<i32, [V; 7]>,
    windows: HashMap<i32, [V; 5]>,
}

struct Lowering<'a, 'b> {
    ctx: &'a mut Context,
    trace: Trace<'b>,
    helpers: &'a mut Helpers,
    edits: Edits,
    hoists: Hoists,
    pointers: Pointers,
}

impl Lowering<'_, '_> {
    fn header(&mut self, map: i32) -> Result<[V; 10]> {
        if let Some(v) = self.hoists.header {
            return Ok(v);
        }
        let v = Site::new(gmem_lower::HEADER, map)
            .emit(self.ctx, self.edits.at(self.hoists.header_at))?;
        self.hoists.header = Some(v);
        Ok(v)
    }

    fn invariant(
        &mut self,
        map: i32,
        hdr: &[V; 10],
        inv: Option<Invariant>,
    ) -> Result<Option<[V; 7]>> {
        let Some(inv) = inv else { return Ok(None) };
        if let Some(&v) = self.hoists.invariant.get(&inv.key) {
            return Ok(Some(v));
        }
        let id = self.helpers.base(self.ctx, map, true, false)?;
        let mut site = Site::new(gmem_lower::INVARIANT, id);
        site.lo = Some(inv.lo);
        site.hi = Some(inv.hi);
        site.header = hdr;
        site.request.memory = self.ctx.resources.cache(RAW_BASE, false);
        site.request.flags = i32::from(inv.reconstruct) * gmem_lower::RECONSTRUCT;
        let values = site.emit(self.ctx, self.edits.at(inv.at))?;
        self.hoists.invariant.insert(inv.key, values);
        Ok(Some(values))
    }

    fn window(
        &mut self,
        map: i32,
        window: Window,
        hdr: &[V; 10],
        inv: Option<Invariant>,
    ) -> Result<[V; 5]> {
        if let Some(&v) = self.hoists.windows.get(&window.key) {
            return Ok(v);
        }
        let mut address = Site::new(gmem_lower::ADDRESS, 0);
        address.lo = Some(window.lo);
        address.hi = Some(window.hi);
        address.dynamic = window.dynamic;
        address.request.mask = window.mask;
        address.request.min = window.min;
        address.request.max = window.max;
        address.request.end = window.end;
        address.request.flags = i32::from(window.reconstruct) * gmem_lower::RECONSTRUCT;
        if window.mask == -1
            && let Some(v) = window.dynamic
        {
            (address.request.align_op, address.request.align_value) = self.trace.alignment(v);
        }
        let addr: [V; 3] = address.emit(self.ctx, self.edits.at(window.at))?;
        let invariant = self.invariant(map, hdr, inv)?;
        let id = self
            .helpers
            .base(self.ctx, map, false, invariant.is_some())?;
        let mut site = Site::new(gmem_lower::WINDOW, id);
        site.header = hdr;
        site.invariant = invariant.as_ref().map_or(&[], |v| v.as_slice());
        site.address = &addr;
        site.request.memory = self.ctx.resources.cache(RAW_BASE, false);
        let values = site.emit(self.ctx, self.edits.at(window.at))?;
        self.hoists.windows.insert(window.key, values);
        Ok(values)
    }

    // Vector stores fold only when all remaining lanes are present in order.
    // Loads may have dead lanes. Capture the helper's private memory immediately
    // on return so another load can never overwrite a pending result.
    fn followers(&self, pc: usize) -> Vec<usize> {
        let code = self.trace.code;
        let head = &code[pc];
        let block = &self.trace.graph.blocks[self.trace.graph.index[pc]];
        let mut followers = Vec::new();
        for (next, inst) in code.iter().enumerate().take(block.end).skip(pc + 1) {
            let matched = gmem_lower::feo_ryu_gmem_follow(
                inst.op,
                inst.storage,
                inst.count,
                inst.group,
                inst.lane,
                head.op,
                head.count,
                head.group,
                followers.len() as i32 + 1,
            );
            if matched < 0 {
                break;
            }
            if matched > 0 {
                followers.push(next);
                if inst.lane == head.count - 1 {
                    break;
                }
            }
        }
        followers
    }

    fn capture(&mut self, pc: usize) {
        let memory = self.ctx.resources.memory(RAW_VECTOR, 0);
        for next in self.followers(pc) {
            let follower = &self.trace.code[next];
            let word = self.ctx.local();
            self.edits.at(pc).push(Inst {
                storage: kind::LOCAL_MEMORY,
                ..Inst::new(
                    op::LOAD,
                    [word],
                    [V::Const(memory), V::Const(follower.lane - 1)],
                )
            });
            self.edits
                .at(next)
                .push(Inst::new(op::COPY, follower.dst.clone(), [word]));
            self.edits.remove.insert(next);
        }
    }

    fn call(&mut self, pc: usize, site: Site<'_>) -> Result<()> {
        let op = site.op.unwrap();
        let out = self.edits.at(pc);
        if op.dst.is_empty() {
            site.emit::<0>(self.ctx, out)?;
        } else {
            let [result] = site.emit(self.ctx, out)?;
            out.push(Inst::new(op::COPY, op.dst.clone(), [result]));
        }
        Ok(())
    }

    fn direct(&mut self, pc: usize, target: Target, mut offset: V, delta: i32) -> Result<bool> {
        let inst = &self.trace.code[pc];
        if delta != 0 {
            let mut add = Site::new(gmem_lower::OFFSET, 0);
            add.lo = Some(offset);
            add.request.delta = delta;
            [offset] = add.emit(self.ctx, self.edits.at(pc))?;
        }
        // The offline Vulkan target supports signed atomic min/max and uses
        // aligned descriptors. Only subword accesses require a typed helper.
        if inst.storage == GLOBAL {
            let Some(binding) =
                self.ctx
                    .resources
                    .storage(target.bank, target.word, inst.op != op::LOAD)
            else {
                return Ok(false);
            };
            if inst.coherent {
                self.ctx.resources.coherent(binding);
            }
            let mut site = Site::operation(gmem_lower::INLINE, binding, inst);
            site.lo = Some(offset);
            site.emit::<0>(self.ctx, self.edits.at(pc))?;
            if inst.op == op::LOAD {
                self.edits.track(pc);
            }
        } else {
            let Some(id) = self.helpers.typed(self.ctx, inst, &[target], false, None)? else {
                return Ok(false);
            };
            let mut site = Site::operation(gmem_lower::HELPER, id, inst);
            site.lo = Some(offset);
            self.call(pc, site)?;
        }
        Ok(true)
    }

    fn raw(&mut self, access: &Access) -> Result<bool> {
        let pc = access.pc;
        let inst = &self.trace.code[pc];
        let vector = inst.storage == GLOBAL && inst.count > 1 && inst.lane == 0;
        let mut lanes = if vector && inst.op == op::LOAD {
            inst.count
        } else {
            1
        };
        self.ctx.note(format!("Global memory operation \"{}\" traced to no storage buffer: it goes through the memory pool table.",opcode(inst.op)));
        self.pointers
            .record(self.ctx, &self.trace, &self.edits, inst)?;
        if let Some(window) = access.window {
            let Some(map) = map_binding(self.ctx) else {
                return Ok(false);
            };
            let hdr = self.header(map)?;
            let base = self.window(map, window, &hdr, access.invariant)?;
            let id = self
                .helpers
                .offset(self.ctx, inst.storage, lanes, window.guarded)?;
            let mut member = Site::operation(gmem_lower::MEMBER, id, inst);
            member.window = &base;
            member.header = &hdr;
            member.request.delta = window.delta;
            member.request.flags = i32::from(window.guarded) * gmem_lower::GUARDED;
            self.call(pc, member)?;
        } else {
            let mut at = pc;
            let mut payload = Vec::new();
            if vector && inst.op == op::STORE {
                let followers = self.followers(pc);
                if followers.len() + 1 == inst.count as usize {
                    lanes = inst.count;
                    for next in followers {
                        payload.push(self.trace.code[next].src[2]);
                        self.edits.remove.insert(next);
                        at = next;
                    }
                }
            }
            let Some(id) =
                self.helpers
                    .raw(self.ctx, inst, lanes, true, access.invariant.is_some())?
            else {
                return Ok(false);
            };
            let map =
                map_binding(self.ctx).ok_or_else(|| anyhow!("Missing global pool mapping"))?;
            let hdr = self.header(map)?;
            let invariant = self.invariant(map, &hdr, access.invariant)?;
            let mut call = Site::operation(gmem_lower::HELPER, id, inst);
            call.header = &hdr;
            call.invariant = invariant.as_ref().map_or(&[], |v| v.as_slice());
            call.followers = &payload;
            self.call(at, call)?;
        }
        if lanes > 1 && inst.op == op::LOAD {
            self.capture(pc);
        }
        Ok(true)
    }

    fn replace(&mut self, access: &Access) -> Result<bool> {
        let pc = access.pc;
        let inst = &self.trace.code[pc];
        if let Some((target, offset, delta)) = access.path.direct {
            return self.direct(pc, target, offset, delta);
        }
        if access.path.targets.is_empty() {
            return self.raw(access);
        }
        let mut fallback = None;
        if access.path.untraced {
            fallback = self.helpers.raw(self.ctx, inst, 1, false, false)?;
            if fallback.is_some() {
                self.ctx.note(format!("Global memory operation \"{}\" traced to a storage buffer on some paths only: the others go through the memory pool table.",opcode(inst.op)));
                self.pointers
                    .record(self.ctx, &self.trace, &self.edits, inst)?;
            }
        }
        let Some(id) = self
            .helpers
            .typed(self.ctx, inst, &access.path.targets, true, fallback)?
        else {
            return Ok(false);
        };
        self.call(pc, Site::operation(gmem_lower::HELPER, id, inst))?;
        Ok(true)
    }

    fn run(mut self) -> Result<Edits> {
        // Apple G13/G14 mesh compilers miscompile the coalesced raw path.
        // Respect the same native task/mesh exception on all host generations.
        let schedule = self
            .trace
            .schedule(!self.ctx.job["stage_memory"].is_array())?;
        self.hoists.header_at = schedule.header;
        for access in schedule.accesses {
            if !self.edits.remove.insert(access.pc) {
                continue;
            }
            if !self.replace(&access)? {
                // Preserve the translator's documented reserve-failure behavior.
                let inst = &self.trace.code[access.pc];
                self.ctx.note(format!(
                    "Failed to reserve storage buffer for global memory operation \"{}\".",
                    opcode(inst.op)
                ));
                for &dst in &inst.dst {
                    self.edits
                        .at(access.pc)
                        .push(Inst::new(op::COPY, [dst], [V::Const(0)]));
                }
            }
        }
        self.pointers.flush(self.ctx)?;
        Ok(self.edits)
    }
}

pub(crate) fn lower(ctx: &mut Context) -> Result<()> {
    let mut helpers = Helpers::default();
    // Raw helpers contain final physical-address instructions themselves.
    // Process only the functions that were present before materialization.
    for i in 0..ctx.functions.len() {
        if !ctx.functions[i].ops.iter().any(is_global) {
            continue;
        }
        let code = std::mem::take(&mut ctx.functions[i].ops);
        for inst in code.iter().filter(|i| is_global(i)) {
            let required = match inst.op {
                op::LOAD => 2,
                op::ATOMIC_COMPARE_AND_SWAP => 4,
                _ => 3,
            };
            ensure!(
                inst.src.len() >= required && (0..=4).contains(&inst.count),
                "Invalid global memory operation"
            );
        }
        let graph = Graph::new(&code)?;
        let trace = Trace::new(ctx, &code, &graph)?;
        let edits = Lowering {
            ctx,
            trace,
            helpers: &mut helpers,
            edits: Edits::default(),
            hoists: Hoists::default(),
            pointers: Pointers::default(),
        }
        .run()?;
        ctx.functions[i].ops = edits.apply(code);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod differential;
