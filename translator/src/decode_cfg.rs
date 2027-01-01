// SPDX-License-Identifier: MIT
//! Maxwell control-flow discovery for the offline translator. Adapted from
//! Ryujinx.Graphics.Shader/Decoders/{Decoder,Block,InstOp,InstDecoders}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::decode_graph::{self, Scan, block_flags};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

// InstName and InstProps are pinned with the table that supplies both.
const BRA: u8 = 13;
const BRK: u8 = 14;
const BRX: u8 = 15;
const CAL: u8 = 16;
const CONT: u8 = 20;
const EXIT: u8 = 31;
const IMNMX: u8 = 67;
const LDC: u8 = 81;
const MOV32I: u8 = 94;
const PBK: u8 = 99;
const PCNT: u8 = 100;
const SHL: u8 = 126;
const SSY: u8 = 128;
const SYNC: u8 = 149;
const RD: u16 = 1;
const RD2: u16 = 2;
const RB: u16 = 1 << 3;
const IB: u16 = 1 << 5;
const TEX: u16 = 1 << 12;
const TEX_B: u16 = 1 << 13;
const BRANCH: u16 = 1 << 14;
const SLOTS: usize = 1 << 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub(super) enum Error {
    Input = -1,
    Split = -2,
    Missing = -3,
}

pub(super) struct Image<'a> {
    pub code: &'a [u8],
    pub start: u64,
    pub constants: &'a [u8],
    pub slots: &'a [u16; SLOTS],
    pub rows: &'a [u32],
}

impl Image<'_> {
    pub(super) fn op(&self, pc: u64) -> Result<Op, Error> {
        let bytes = self
            .code
            .get(self.start.wrapping_add(pc) as usize..)
            .and_then(|s| s.first_chunk())
            .ok_or(Error::Missing)?;
        let raw = u64::from_le_bytes(*bytes);
        let row = self.slots[(raw >> 50) as usize];
        let &meta = self.rows.get(row as usize).ok_or(Error::Input)?;
        Ok(Op {
            pc,
            raw,
            row,
            name: meta as u8,
            props: (meta >> 8) as u16,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Op {
    pub pc: u64,
    pub raw: u64,
    // Keep the exact row through CFG splits so emission need not dispatch again.
    pub row: u16,
    pub name: u8,
    pub props: u16,
}

pub(super) fn target(pc: u64, raw: u64) -> u64 {
    let relative = ((raw >> 20) as i32) << 8 >> 8;
    pc.wrapping_add(8).wrapping_add_signed(relative as i64)
}

impl Op {
    pub(super) fn target(self) -> u64 {
        target(self.pc, self.raw)
    }

    fn unconditional(self) -> bool {
        self.raw >> 16 & 15 == 7 && (!matches!(self.name, BRA | EXIT) || self.raw & 31 == 15)
    }

    fn ra(self) -> u8 {
        (self.raw >> 8) as u8
    }

    fn imm20(self) -> usize {
        ((self.raw >> 37 & 0x80000) | (self.raw >> 20 & 0x7ffff)) as usize
    }

    fn writes(self, reg: u8) -> bool {
        self.props & (RD | RD2) != 0
            && (self.raw as u8 == reg || (self.props & RD2 != 0 && (self.raw >> 28) as u8 == reg))
    }

    fn clobbers(self, reg: u8) -> bool {
        if self.name == CAL || self.writes(reg) {
            return true;
        }
        // LastRegisterWrite includes consecutive destinations, unlike the
        // backwards breadth-first lookup used for the immediate pattern.
        let width = match self.name {
            150 | 151 => (self.raw >> 31 & 15).count_ones(), // TEX, TEX.B
            2 | 81..=84 | 139..=142 => 4,                    // ALD, LDC/G/L/S, SULD
            23 | 24 | 26..=28 | 32 | 56 => 2,                // CS2R, doubles, F2F, I2F
            _ if self.props & TEX != 0 => 4,
            _ => 1,
        };
        (self.props & RD != 0 && (reg as u32).wrapping_sub(self.raw as u8 as u32) < width)
            || (self.props & RD2 != 0 && reg as u32 == (self.raw >> 28) as u8 as u32 + 1)
    }

    fn defines(self, reg: u8) -> bool {
        reg != 255 && self.props & RD != 0 && self.raw as u8 == reg && self.unconditional()
    }

    fn pop(self) -> Option<u8> {
        match self.name {
            PBK => Some(BRK),
            PCNT => Some(CONT),
            SSY => Some(SYNC),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Block {
    pub addr: u64,
    pub end: u64,
    order: usize,
    pub ops: Vec<Op>,
    pub pred: Vec<usize>,
    pub succ: Vec<usize>,
    pushes: Vec<Push>,
    pub links: Vec<usize>,
}

impl Block {
    pub(super) fn has_next(&self) -> bool {
        self.ops
            .last()
            .is_some_and(|op| op.props & BRANCH == 0 || !op.unconditional())
    }
}

#[derive(Clone, Copy)]
struct Push {
    pc: u64,
    target: usize,
    pop: u8,
}

#[derive(Clone, Copy)]
struct Location {
    block: usize,
    index: usize,
}

#[derive(Default)]
pub(super) struct Reads {
    pub size: usize,
    // Keep runs of unavailable C1 words for diagnostics. Each read
    // contributes a zero displacement while discovering branch targets.
    pub misses: Vec<(usize, usize)>,
}

#[derive(Default)]
pub(super) struct Function {
    // The node array doubles as the discovery FIFO. Only decoded nodes
    // participate in interval lookup and indirect branch analysis.
    pub blocks: Vec<Block>,
    ids: HashMap<u64, usize>,
    pub sorted: BTreeMap<u64, usize>,
    calls: Vec<u64>,
    pub callers: Vec<usize>,
    // (push PC, consuming block) in original Local() allocation order.
    pub links: Vec<(u64, usize)>,
}

impl Function {
    fn enqueue(&mut self, addr: u64) -> usize {
        *self.ids.entry(addr).or_insert_with(|| {
            let id = self.blocks.len();
            self.blocks.push(Block {
                addr,
                end: addr,
                order: id,
                ..Block::default()
            });
            id
        })
    }

    fn edge(&mut self, from: usize, target: usize, next: bool) {
        self.blocks[target].pred.push(from);
        if next {
            self.blocks[from].succ.insert(0, target);
        } else {
            self.blocks[from].succ.push(target);
        }
    }

    fn split(&mut self, left: usize, right: usize) -> Result<(), Error> {
        let addr = self.blocks[right].addr;
        let a = &mut self.blocks[left];
        let cut = a.ops.partition_point(|op| op.pc < addr);
        if cut == a.ops.len() {
            return Err(Error::Split);
        }
        let ops = a.ops.split_off(cut);
        let pushes = a
            .pushes
            .split_off(a.pushes.partition_point(|p| p.pc < addr));
        let order = a.order;
        let end = std::mem::replace(&mut a.end, addr);
        let links = std::mem::take(&mut a.links);
        for &index in &links {
            self.links[index].1 = right;
        }
        // Move one predecessor per edge, even for duplicate and self edges.
        let succ = std::mem::replace(&mut a.succ, vec![right]);
        for &to in &succ {
            if let Some(p) = self.blocks[to].pred.iter_mut().find(|p| **p == left) {
                *p = right;
            }
        }
        let b = &mut self.blocks[right];
        b.end = end;
        b.order = order;
        b.ops = ops;
        b.pushes = pushes;
        b.pred.push(left);
        b.succ = succ;
        b.links = links;
        Ok(())
    }

    fn fill(&mut self, image: &Image<'_>, id: usize, scan: &mut Scan<'_>) -> Result<(), Error> {
        let start = self.blocks[id].addr;
        if let Some((_, &left)) = self.sorted.range(..start).next_back()
            && start < self.blocks[left].end
        {
            return self.split(left, id);
        }
        let limit = self
            .sorted
            .range(start..)
            .next()
            .map_or(u64::MAX, |(&a, _)| a);
        let mut pc = start;
        while pc.wrapping_add(7) < limit {
            if pc & 31 == 0 {
                pc = pc.wrapping_add(8); // scheduling word
                continue;
            }
            let op = image.op(pc)?;
            // Discovery order is authoritative for patch attributes. A later
            // split moves existing instructions without revisiting them.
            let meta = u64::from(op.name) | u64::from(op.props & TEX_B);
            scan.usage.maxwell(scan.stage, [op.raw, meta], scan.outputs);
            if let Some(pop) = op.pop() {
                let target = self.enqueue(op.target());
                self.blocks[id].pushes.push(Push { pc, target, pop });
            }
            self.blocks[id].ops.push(op);
            pc = pc.wrapping_add(8);
            if op.props & BRANCH != 0 {
                break;
            }
        }
        self.blocks[id].end = pc;
        if let Some(&op) = self.blocks[id].ops.last() {
            if op.name == CAL {
                self.calls.push(op.target());
            } else if op.name == BRA {
                let to = self.enqueue(op.target());
                self.edge(id, to, false);
            }
            if self.blocks[id].has_next() {
                let to = self.enqueue(pc);
                self.edge(id, to, true);
            }
        }
        Ok(())
    }

    // Propagate each PBK/PCNT/SSY separately. The restore records ensure
    // that a predicated pop consumes the stack on its taken path only.
    fn propagate(&mut self, order: &[usize]) -> Result<(), Error> {
        if !self.blocks.iter().any(|b| !b.pushes.is_empty()) {
            return Ok(());
        }
        enum Task {
            Visit(usize),
            Truncate(usize),
            Restore(Push),
        }
        let mut work = Vec::new();
        let mut stack = Vec::new();
        let mut seen = vec![0; self.blocks.len()];
        let mut generation = 0usize;
        let mut branches = Vec::new();
        for &root in order {
            for start in 0..self.blocks[root].pushes.len() {
                generation += 1;
                let origin = self.blocks[root].pushes[start];
                work.push(Task::Visit(root));
                while let Some(task) = work.pop() {
                    let current = match task {
                        Task::Visit(id) => id,
                        Task::Truncate(n) => {
                            stack.truncate(n);
                            continue;
                        }
                        Task::Restore(push) => {
                            stack.push(push);
                            continue;
                        }
                    };
                    if seen[current] == generation {
                        continue;
                    }
                    seen[current] = generation;
                    let b = &self.blocks[current];
                    if !b.pushes.is_empty() {
                        work.push(Task::Truncate(stack.len()));
                        let skip = if current == root { start } else { 0 };
                        stack.extend_from_slice(&b.pushes[skip..]);
                    }
                    let next = if b.has_next() {
                        let &to = b.succ.first().ok_or(Error::Input)?;
                        work.push(Task::Visit(to));
                        Some(to)
                    } else {
                        None
                    };
                    if let Some(&op) = b
                        .ops
                        .last()
                        .filter(|op| matches!(op.name, BRK | CONT | SYNC))
                    {
                        while let Some(push) = stack.pop() {
                            work.push(Task::Restore(push));
                            if push.pop != op.name {
                                continue;
                            }
                            if !stack.is_empty() {
                                work.push(Task::Visit(push.target));
                            } else if !b
                                .links
                                .iter()
                                .any(|&index| self.links[index].0 == origin.pc)
                            {
                                self.blocks[current].links.push(self.links.len());
                                self.links.push((origin.pc, current));
                                self.edge(current, origin.target, false);
                            }
                            break;
                        }
                    } else {
                        branches.clear();
                        branches.extend(b.succ.iter().copied().filter(|&to| Some(to) != next));
                        branches.sort_unstable_by_key(|&to| self.blocks[to].addr);
                        work.extend(branches.iter().rev().copied().map(Task::Visit));
                    }
                }
            }
        }
        Ok(())
    }

    fn at(&self, loc: Location) -> Op {
        self.blocks[loc.block].ops[loc.index]
    }

    fn first_write(&self, seen: &mut HashSet<usize>, loc: Location, reg: u8) -> Option<Location> {
        seen.insert(loc.block);
        let mut queue = VecDeque::from([loc]);
        while let Some(Location { block, index }) = queue.pop_front() {
            let b = &self.blocks[block];
            if let Some(index) = b.ops[..index].iter().rposition(|op| op.writes(reg)) {
                return Some(Location { block, index });
            }
            for &p in &b.pred {
                if seen.insert(p) {
                    queue.push_back(Location {
                        block: p,
                        index: self.blocks[p].ops.len(),
                    });
                }
            }
        }
        None
    }

    fn last_write(&self, loc: Location, reg: u8) -> Option<usize> {
        self.blocks[loc.block].ops[..loc.index]
            .iter()
            .rposition(|op| op.clobbers(reg))
    }

    fn reaches(&self, def: Location, usage: Location) -> bool {
        let reg = self.at(usage).ra();
        def.block == usage.block
            && self.at(def).defines(reg)
            && self.last_write(usage, reg) == Some(def.index)
    }

    // A non-immediate IMNMX can still be bounded if every incoming path
    // defines its source with an unconditional, full-mask MOV32I.
    fn register_limit(&self, loc: Location) -> Option<usize> {
        let reg = self.at(loc).ra();
        if reg == 255 {
            return Some(0);
        }
        let mut pending = vec![loc];
        let mut seen = HashSet::new();
        let mut max = None;
        while let Some(loc) = pending.pop() {
            let b = &self.blocks[loc.block];
            if let Some(i) = self.last_write(loc, reg) {
                let op = b.ops[i];
                if op.name != MOV32I || !op.defines(reg) || op.raw >> 12 & 15 != 15 {
                    return None;
                }
                max = max.max(Some((op.raw >> 20) as u32 as usize));
                continue;
            }
            if loc.block == 0 || b.pred.is_empty() {
                return None;
            }
            for &p in &b.pred {
                if seen.insert(p) {
                    pending.push(Location {
                        block: p,
                        index: self.blocks[p].ops.len(),
                    });
                }
            }
        }
        max
    }

    fn table(&self, block: usize, available: usize) -> Option<(usize, usize)> {
        // Trace BRX <- LDC c[1] <- SHL 2 <- IMNMX.U32. The original lookup
        // shares one visited set across all three predecessor searches.
        let brx = Location {
            block,
            index: self.blocks[block].ops.len().checked_sub(1)?,
        };
        let mut seen = HashSet::new();
        let ldc = self.first_write(&mut seen, brx, self.at(brx).ra())?;
        let load = self.at(ldc);
        if load.name != LDC || load.raw >> 36 & 31 != 1 || load.raw >> 44 & 3 != 0 {
            return None;
        }
        let base = (load.raw >> 20) as u16 as usize;
        let shl = self.first_write(&mut seen, ldc, load.ra())?;
        let shift = self.at(shl);
        if shift.name != SHL || shift.props & IB == 0 || shift.imm20() != 2 {
            return None;
        }
        let imnmx = self.first_write(&mut seen, shl, shift.ra())?;
        let min = self.at(imnmx);
        if min.name != IMNMX || min.raw >> 48 & 1 != 0 || min.raw >> 39 & 15 != 7 {
            return None;
        }
        if min.props & IB != 0 {
            return Some((base, min.imm20() + 1));
        }
        if min.props & RB != 0
            || min.raw >> 43 & 3 != 0
            || load.raw >> 48 & 7 != 4
            || base & 0x8003 != 0
            || !self.reaches(imnmx, shl)
            || !self.reaches(shl, ldc)
            || !self.reaches(ldc, brx)
        {
            return None;
        }
        let count = self.register_limit(imnmx)? + 1;
        (base + count * 4 <= available).then_some((base, count))
    }

    fn indirect(&mut self, image: &Image<'_>, reads: &mut Reads, order: &[usize]) -> bool {
        let mut changed = false;
        for &id in order {
            let b = &self.blocks[id];
            let Some(&op) = b.ops.last().filter(|op| op.name == BRX) else {
                continue;
            };
            if b.succ.len() != usize::from(b.has_next()) {
                continue;
            }
            let Some((base, count)) = self.table(id, image.constants.len()) else {
                continue;
            };
            changed = true;
            reads.size = reads.size.max(base + count * 4);
            let bytes = image.constants.get(base..).unwrap_or_default();
            let (words, _) = bytes.as_chunks::<4>();
            let valid = count.min(words.len());
            let mut seen = HashSet::new();
            for &word in &words[..valid] {
                let dest = op.target().wrapping_add(u32::from_le_bytes(word) as u64);
                if seen.insert(dest) {
                    let target = self.enqueue(dest);
                    self.edge(id, target, false);
                }
            }
            if valid < count {
                reads.misses.push((base + valid * 4, count - valid));
                if seen.insert(op.target()) {
                    let target = self.enqueue(op.target());
                    self.edge(id, target, false);
                }
            }
        }
        changed
    }

    fn decode(
        image: &Image<'_>,
        entry: u64,
        reads: &mut Reads,
        scan: &mut Scan<'_>,
    ) -> Result<Self, Error> {
        let mut f = Self::default();
        f.enqueue(entry);
        let mut id = 0;
        loop {
            while id < f.blocks.len() {
                f.fill(image, id, scan)?;
                f.sorted.insert(f.blocks[id].addr, id);
                id += 1;
            }
            let order: Vec<_> = f.sorted.values().copied().collect();
            f.propagate(&order)?;
            if !f.indirect(image, reads, &order) {
                return Ok(f);
            }
        }
    }

    fn write(&self, out: &mut Vec<u64>) -> Result<(), Error> {
        out.push(self.callers.len() as u64);
        out.extend(self.callers.iter().map(|&id| id as u64));
        out.push(self.blocks.len() as u64);
        let mut indices = vec![0; self.blocks.len()];
        for (n, (&addr, &id)) in self.sorted.iter().enumerate() {
            indices[id] = n as u64;
            out.push(addr);
        }
        // Preserve the original scan order when publishing split fragments.
        let mut pushes = HashMap::new();
        let mut order: Vec<_> = (0..self.blocks.len()).collect();
        order.sort_unstable_by_key(|&id| (self.blocks[id].order, self.blocks[id].addr));
        for id in order {
            let b = &self.blocks[id];
            out.extend([
                indices[id],
                b.end,
                b.ops.first().map_or(0, |op| op.pc),
                block_flags(b.ops.len(), b.has_next(), b.pushes.len()),
            ]);
            // Publish op indices only for stack pushes. Resolve sync links
            // after all split fragments have their final sorted identities.
            if !b.pushes.is_empty() {
                for (i, op) in b.ops.iter().enumerate() {
                    if op.pop().is_some() {
                        out.push(i as u64);
                    }
                }
                for (i, push) in b.pushes.iter().enumerate() {
                    if pushes
                        .insert(push.pc, (indices[id] << 32) | i as u64)
                        .is_some()
                    {
                        return Err(Error::Input);
                    }
                }
            }
            for edges in [&b.pred, &b.succ] {
                out.push(edges.len() as u64);
                out.extend(edges.iter().map(|&to| indices[to]));
            }
        }
        out.push(self.links.len() as u64);
        for &(pc, id) in &self.links {
            let push = *pushes.get(&pc).ok_or(Error::Input)?;
            out.extend([push, indices[id]]);
        }
        Ok(())
    }
}

pub(super) struct Graph {
    pub reads: Reads,
    pub keys: Vec<u64>,
    pub functions: Vec<Function>,
}

pub(super) fn discover(image: &Image<'_>, scan: &mut Scan<'_>) -> Result<Graph, Error> {
    let mut reads = Reads::default();
    let mut keys = vec![0];
    let mut ids = HashMap::from([(0, 0)]);
    let mut functions = Vec::new();
    while let Some(&entry) = keys.get(functions.len()) {
        let f = Function::decode(image, entry, &mut reads, scan)?;
        for &addr in &f.calls {
            ids.entry(addr).or_insert_with(|| {
                keys.push(addr);
                keys.len() - 1
            });
        }
        functions.push(f);
    }
    for caller in 0..functions.len() {
        for addr in std::mem::take(&mut functions[caller].calls) {
            let callers = &mut functions[ids[&addr]].callers;
            if callers.last() != Some(&caller) {
                callers.push(caller);
            }
        }
    }
    Ok(Graph {
        reads,
        keys,
        functions,
    })
}

fn decode(image: &Image<'_>, scan: &mut Scan<'_>) -> Result<Vec<u64>, Error> {
    let Graph {
        reads,
        keys,
        functions,
    } = discover(image, scan)?;
    let mut out = vec![reads.size as u64, reads.misses.len() as u64];
    for (pos, count) in reads.misses {
        out.extend([pos as u64, count as u64]);
    }
    out.push(keys.len() as u64);
    out.extend(keys);
    for f in functions {
        f.write(&mut out)?;
    }
    Ok(out)
}

pub(super) fn graph(
    input: decode_graph::Image<'_>,
    rows: &[u32],
    scan: &mut Scan<'_>,
) -> Result<Vec<u64>, i32> {
    let image = Image {
        code: input.code,
        start: input.start,
        constants: input.constants,
        slots: input.slots.try_into().map_err(|_| Error::Input as i32)?,
        rows,
    };
    decode(&image, scan).map_err(|err| err as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null;

    const EXIT_OP: u64 = 0xe300_0000_0007_000f;
    const NOP: u64 = 0x50b0_0000_0007_0000;
    const BRA_OP: u64 = 0xe240_0000_0007_000f;
    const BRX_OP: u64 = 0xe250_0000_0007_070f;
    const SHIFT: u64 = 0x3848_0000_0027_0506;
    const LOAD: u64 = 0xef94_0010_0007_0607;
    const MIN_IMM: u64 = 0x3820_0380_0007_0405;
    const MIN_CBUF: u64 = 0x4c20_0380_0007_0405;
    const MOV: u64 = 0x0100_0000_0007_f004;
    const PUSH: u64 = 0xe290_0000_0000_0000;
    const POP: u64 = 0xf0f8_0000_0007_0000;

    struct Fixture {
        slots: Box<[u16; SLOTS]>,
        rows: Vec<u32>,
    }

    impl Fixture {
        fn new() -> Self {
            let mut slots = Box::new([0; SLOTS]);
            let mut rows = vec![0];
            for (raw, name, props) in [
                (EXIT_OP, EXIT, BRANCH),
                (BRA_OP, BRA, BRANCH),
                (BRX_OP, BRX, BRANCH),
                (SHIFT, SHL, RD | IB),
                (LOAD, LDC, RD),
                (MIN_IMM, IMNMX, RD | IB),
                (MIN_CBUF, IMNMX, RD),
                (MOV, MOV32I, RD),
                (PUSH, SSY, 0),
                (POP, SYNC, BRANCH),
            ] {
                slots[(raw >> 50) as usize] = rows.len() as u16;
                rows.push(name as u32 | (props as u32) << 8);
            }
            Self { slots, rows }
        }

        fn run(&self, code: &[u64], start: u64, cb: &[u8], out: &mut [u64]) -> i32 {
            // SAFETY: All buffers are disjoint and live through the call.
            unsafe {
                decode_graph::feo_ryu_decode_graph(
                    code.as_ptr().cast(),
                    size_of_val(code) as i32,
                    start,
                    cb.as_ptr(),
                    cb.len() as i32,
                    self.slots.as_ptr(),
                    SLOTS as i32,
                    self.rows.as_ptr(),
                    self.rows.len() as i32,
                    null(),
                    0,
                    null(),
                    0,
                    0,
                    0,
                    out.as_mut_ptr(),
                    out.len() as i32,
                )
            }
        }
    }

    fn relative(from: usize, to: usize) -> u64 {
        (((to as i64 - from as i64 - 1) * 8) as u64 & 0xff_ffff) << 20
    }

    #[test]
    fn scheduled_self_branches_preserve_wire_layout_and_short_buffers() {
        let fixture = Fixture::new();
        // Vary the code base, scheduling slots and signed displacement.
        for words in (1..=128).filter(|i| i % 4 != 0) {
            for offset in 0..8 {
                let mut code = vec![NOP; offset + words + 1];
                code[offset + words] = BRA_OP | relative(words, 0);
                let expected = [
                    0,
                    0,
                    1,
                    0,
                    0,
                    1,
                    0, // C1, notes, function, callers, sorted block
                    0,
                    (words as u64 + 1) * 8,
                    8,
                    (words - words / 4) as u64,
                    1,
                    0,
                    1,
                    0,
                    0, // self predecessor, self successor, no sync
                    0,
                    0,
                    0,
                    0,
                    0, // empty feature and attribute sets
                ];
                let mut output = [u64::MAX; 21];
                for cap in [0, 20, 21] {
                    let n = fixture.run(&code, offset as u64 * 8, &[], &mut output[..cap]);
                    assert_eq!(n, 21);
                    assert_eq!(output, if cap < 21 { [u64::MAX; 21] } else { expected });
                }
            }
        }
    }

    #[test]
    fn predicated_pop_restores_stack_on_fallthrough() {
        let fixture = Fixture::new();
        let code = [0, PUSH | relative(1, 5), POP ^ (7 << 16), POP, 0, EXIT_OP];
        let expected = [
            0,
            0,
            1,
            0,
            0,
            3,
            0,
            24,
            40,
            0,
            24,
            8,
            0x3_0000_0002,
            0,
            0,
            2,
            1,
            2, // one push at op 0, fallthrough
            2,
            48,
            40,
            1,
            2,
            0,
            1,
            0,
            1,
            32,
            24,
            1,
            1,
            0,
            1,
            2,
            2,
            0,
            0,
            0,
            1, // two consumers of block 0's first push
            0,
            0,
            0,
            0,
            0,
        ];
        let mut output = [0; 64];
        let n = fixture.run(&code, 0, &[], &mut output);
        assert_eq!(n as usize, expected.len());
        assert_eq!(&output[..expected.len()], expected);
    }

    #[test]
    fn indirect_ranges_and_constant_read_diagnostics() {
        let fixture = Fixture::new();
        for count in 1..=16 {
            for base in (0..64).step_by(4) {
                for dynamic in [false, true] {
                    let min = if dynamic {
                        MIN_CBUF
                    } else {
                        MIN_IMM | ((count - 1) << 20)
                    };
                    let code = [
                        0,
                        MOV | ((count - 1) << 20),
                        min,
                        SHIFT,
                        0,
                        LOAD | (base << 20),
                        BRX_OP,
                        EXIT_OP,
                    ];
                    let extent = base + count * 4;
                    for short in [false, true] {
                        let cb = vec![0; extent as usize - usize::from(short)];
                        let mut out = [0; 64];
                        let n = fixture.run(&code, 0, &cb, &mut out);
                        assert!(n > 0);
                        if dynamic && short {
                            // A runtime bound must fit entirely within C1.
                            assert_eq!(&out[..7], &[0, 0, 1, 0, 0, 1, 0]);
                        } else if short {
                            assert_eq!(&out[..10], &[extent, 1, extent - 4, 1, 1, 0, 0, 2, 0, 56]);
                        } else {
                            // All table entries share a single successor.
                            assert_eq!(&out[..8], &[extent, 0, 1, 0, 0, 2, 0, 56]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rejects_invalid_spans_slots_and_missing_code() {
        let mut fixture = Fixture::new();
        let mut output = [99; 8];
        assert_eq!(fixture.run(&[0], 0, &[], &mut output), -3);
        assert_eq!(fixture.run(&[0, EXIT_OP], 1, &[], &mut output), -3);
        fixture.slots[(EXIT_OP >> 50) as usize] = u16::MAX;
        assert_eq!(fixture.run(&[0, EXIT_OP], 0, &[], &mut output), -1);
        for (size, slots, capacity) in [(-1, SLOTS, 8), (1, SLOTS, 8), (0, 0, 8), (0, SLOTS, -1)] {
            // SAFETY: Null is rejected for every nonempty input before slicing.
            let n = unsafe {
                decode_graph::feo_ryu_decode_graph(
                    null(),
                    size,
                    0,
                    null(),
                    0,
                    fixture.slots.as_ptr(),
                    slots as i32,
                    fixture.rows.as_ptr(),
                    fixture.rows.len() as i32,
                    null(),
                    0,
                    null(),
                    0,
                    0,
                    0,
                    output.as_mut_ptr(),
                    capacity,
                )
            };
            assert_eq!(n, -1);
        }
        assert_eq!(output, [99; 8]);
    }
}
