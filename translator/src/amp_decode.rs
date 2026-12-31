// SPDX-License-Identifier: MIT
//! Ampere control-flow discovery for the offline translator. Adapted from
//! Ryujinx.Graphics.Shader/Decoders/{DecoderAmpere,AmpereOp,Block}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const SIZE: u64 = 16;
const BRA: u16 = 0x947;
const BRX: u16 = 0x949;
const BRXU: u16 = 0x958;
const EXIT: u16 = 0x94d;
const KILL: u16 = 0x95b;
const RET: u16 = 0x950;
const CALL: u16 = 0x944;
const LDC: u16 = 0xb82;
const ULDC: u16 = 0xabb;
// Shared with the generated table in installer/src/ryu_ampere.rs.
const GPR: u16 = 1 << 10;
const UR: u16 = 1 << 11;
const SLOTS: usize = 4096;

#[derive(Clone, Copy)]
struct Op(u128);

impl Op {
    fn code(self) -> u16 {
        self.0 as u16 & 0xfff
    }

    fn ra(self) -> u8 {
        (self.0 >> 24) as u8
    }

    fn offset(self) -> i64 {
        // Sign extend the 48-bit word displacement spanning both halves.
        ((self.0 >> 34) as i64) << 16 >> 14
    }

    fn branch(self) -> bool {
        matches!(self.code(), BRA | BRX | BRXU | EXIT | KILL | RET | CALL)
    }

    fn falls_through(self, jump_call: bool) -> bool {
        if self.0 >> 12 & 15 != 7 {
            return true;
        }
        match self.code() {
            CALL => !jump_call,
            BRA | EXIT | KILL => self.0 >> 87 & 15 != 7,
            BRX | BRXU | RET => false,
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
enum Error {
    Input = -1,
    Split = -2,
    Address = -3,
    Missing = -4,
    Overflow = -5,
    Alignment = -6,
}

struct Image<'a> {
    code: &'a [u8],
    start: u64,
    constants: &'a [u8],
    slots: &'a [u16; SLOTS],
    rt: bool,
}

impl Image<'_> {
    fn op(&self, addr: u64) -> Option<Op> {
        let bytes = self.code.get(self.start.wrapping_add(addr) as usize..)?;
        Some(Op(u128::from_le_bytes(*bytes.first_chunk()?)))
    }

    fn direct(&self, next: u64, op: Op) -> Result<u64, Error> {
        if !self.rt {
            return Ok(next.wrapping_add_signed(op.offset()));
        }
        let dest = next
            .checked_add_signed(op.offset())
            .ok_or(Error::Overflow)?;
        if dest & 15 != 0 {
            return Err(Error::Alignment);
        }
        Ok(dest)
    }
}

#[derive(Default)]
struct Block {
    addr: u64,
    end: u64,
    // Range in the original instruction stream, even after a split.
    first: u64,
    count: usize,
    order: usize,
    pred: Vec<usize>,
    succ: Vec<usize>,
}

impl Block {
    fn last(&self, image: &Image<'_>) -> Option<(u64, Op)> {
        let pc = self
            .first
            .wrapping_add(self.count.checked_sub(1)? as u64 * SIZE);
        Some((pc, image.op(pc)?))
    }
}

struct Table {
    base: usize,
    next: usize,
    ended: bool,
    targets: HashSet<u64>,
}

#[derive(Default)]
struct Tables {
    by_pc: HashMap<u64, Table>,
    bases: BTreeSet<usize>,
    read: usize,
}

#[derive(Default)]
struct Function {
    // Node IDs are assigned when enqueued, including forward references.
    // Only processed blocks participate in interval and BRX searches.
    nodes: Vec<Block>,
    ids: HashMap<u64, usize>,
    sorted: BTreeMap<u64, usize>,
    calls: Vec<u64>,
    callers: Vec<usize>,
}

impl Function {
    fn enqueue(&mut self, addr: u64) -> usize {
        *self.ids.entry(addr).or_insert_with(|| {
            let id = self.nodes.len();
            self.nodes.push(Block {
                addr,
                first: addr,
                order: id,
                ..Block::default()
            });
            id
        })
    }

    fn edge(&mut self, from: usize, dest: u64, fallthrough: bool) {
        let to = self.enqueue(dest);
        self.nodes[to].pred.push(from);
        if fallthrough {
            self.nodes[from].succ.insert(0, to);
        } else {
            self.nodes[from].succ.push(to);
        }
    }

    fn split(&mut self, left: usize, right: usize) -> Result<(), Error> {
        let addr = self.nodes[right].addr;
        let a = &mut self.nodes[left];
        let cut = addr.saturating_sub(a.first).div_ceil(SIZE) as usize;
        if cut >= a.count {
            return Err(Error::Split);
        }
        let end = std::mem::replace(&mut a.end, addr);
        let count = std::mem::replace(&mut a.count, cut) - cut;
        let first = a.first.wrapping_add(cut as u64 * SIZE);
        let order = a.order;
        let succ = std::mem::replace(&mut a.succ, vec![right]);
        // One predecessor per edge, including duplicate and self edges.
        for &id in &succ {
            if let Some(p) = self.nodes[id].pred.iter_mut().find(|p| **p == left) {
                *p = right;
            }
        }
        let b = &mut self.nodes[right];
        b.pred.push(left);
        b.succ = succ;
        b.end = end;
        b.count = count;
        b.first = first;
        b.order = order;
        Ok(())
    }

    fn fill(&mut self, id: usize, image: &Image<'_>, jumps: &HashSet<u64>) -> Result<(), Error> {
        let start = self.nodes[id].addr;
        if let Some((_, &left)) = self.sorted.range(..start).next_back()
            && start < self.nodes[left].end
        {
            return self.split(left, id);
        }
        let limit = self
            .sorted
            .range(start..)
            .next()
            .map_or(u64::MAX, |(&a, _)| a);
        let block = &mut self.nodes[id];
        block.end = start;
        loop {
            let addr = block.end;
            if image.rt
                && (addr & 15 != 0 || addr > u64::MAX - SIZE || image.start > u64::MAX - addr - 15)
            {
                return Err(Error::Address);
            }
            if addr.wrapping_add(SIZE - 1) >= limit {
                break;
            }
            let Some(op) = image.op(addr) else {
                if image.rt {
                    return Err(Error::Missing);
                }
                break;
            };
            block.count += 1;
            block.end = addr.wrapping_add(SIZE);
            if op.branch() {
                break;
            }
        }
        let Some((_, op)) = block.last(image) else {
            return Ok(());
        };
        let next = block.end;
        let mut jump_call = false;
        if matches!(op.code(), CALL | BRA) {
            let target = image.direct(next, op)?;
            jump_call = op.code() == CALL && (image.rt || jumps.contains(&target));
            if op.code() == CALL && !jump_call {
                self.calls.push(target);
            } else {
                self.edge(id, target, false);
            }
        }
        if op.falls_through(jump_call) {
            self.edge(id, next, true);
        }
        Ok(())
    }

    // Every incoming path must agree on the last write to the selected
    // register. Uniform and vector registers occupy distinct files.
    fn table_base(&self, image: &Image<'_>, id: usize, brx: Op) -> Option<usize> {
        let (load, rd_mask, write) = if brx.code() == BRXU {
            (ULDC, 63, UR)
        } else {
            (LDC, 255, GPR)
        };
        let mut seen = HashSet::from([id]);
        let mut stack = vec![id];
        let mut base = None;
        'paths: while let Some(id) = stack.pop() {
            let block = &self.nodes[id];
            for i in (0..block.count).rev() {
                let op = image.op(block.first.wrapping_add(i as u64 * SIZE))?;
                if (op.0 >> 16) as u8 & rd_mask != brx.ra() {
                    continue;
                }
                if op.code() == load {
                    let offset = (op.0 >> 38) as i16;
                    if op.0 >> 54 & 31 != 1
                        || op.0 >> 78 & 3 != 0
                        || offset < 0
                        || base.is_some_and(|b| b != offset as usize)
                    {
                        return None;
                    }
                    base = Some(offset as usize);
                    continue 'paths;
                }
                if image.slots[op.code() as usize] & write != 0 {
                    return None;
                }
            }
            if block.pred.is_empty() {
                return None;
            }
            stack.extend(block.pred.iter().copied().filter(|p| seen.insert(*p)));
        }
        base
    }

    fn indirect(&mut self, image: &Image<'_>, tables: &mut Tables) -> bool {
        let mut active = vec![];
        for &id in self.sorted.values() {
            let Some((pc, op)) = self.nodes[id].last(image) else {
                continue;
            };
            if !matches!(op.code(), BRX | BRXU) {
                continue;
            }
            let table = match tables.by_pc.entry(pc) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let Some(base) = self.table_base(image, id, op) else {
                        continue;
                    };
                    tables.bases.insert(base);
                    e.insert(Table {
                        base,
                        next: base,
                        ended: false,
                        targets: HashSet::new(),
                    })
                }
            };
            if !table.ended {
                active.push((id, pc, op));
            }
        }
        let mut changed = false;
        // Discover one distinct target per table and pass. A newly reached
        // switch can bound the preceding table before its next entry.
        for (id, pc, op) in active {
            let Some(table) = tables.by_pc.get_mut(&pc) else {
                continue;
            };
            let next = pc.wrapping_add(SIZE).wrapping_add_signed(op.offset());
            let mut end = image.constants.len();
            if let Some(&base) = tables.bases.range(table.base + 1..).next() {
                end = end.min(base);
            }
            while table.next + 4 <= end {
                let Some(raw) = image.constants[table.next..].first_chunk() else {
                    break;
                };
                let target = next.wrapping_add_signed(i32::from_le_bytes(*raw) as i64);
                table.next += 4;
                tables.read = tables.read.max(table.next);
                if target == 0 {
                    continue;
                }
                if target > i64::MAX as u64 || target & 15 != 0 || image.op(target).is_none() {
                    table.ended = true;
                    break;
                }
                if table.targets.insert(target) {
                    self.edge(id, target, false);
                    changed = true;
                    break;
                }
            }
        }
        changed
    }

    fn decode(
        image: &Image<'_>,
        entry: u64,
        jumps: &HashSet<u64>,
        tables: &mut Tables,
    ) -> Result<Self, Error> {
        let mut f = Self::default();
        f.enqueue(entry);
        let mut id = 0;
        loop {
            while id < f.nodes.len() {
                f.fill(id, image, jumps)?;
                f.sorted.insert(f.nodes[id].addr, id);
                id += 1;
            }
            if !f.indirect(image, tables) {
                break;
            }
        }
        Ok(f)
    }

    fn write(&self, out: &mut Vec<u64>) {
        let mut indices = vec![0; self.nodes.len()];
        out.push(self.callers.len() as u64);
        out.extend(self.callers.iter().map(|&n| n as u64));
        out.push(self.nodes.len() as u64);
        for (index, (&addr, &id)) in self.sorted.iter().enumerate() {
            indices[id] = index as u64;
            out.push(addr);
        }
        // Emit the original scan order for the feature pass, irrespective
        // of the sorted block order consumed by the emitters.
        let mut order: Vec<_> = (0..self.nodes.len()).collect();
        order.sort_unstable_by_key(|&id| (self.nodes[id].order, self.nodes[id].first));
        for id in order {
            let b = &self.nodes[id];
            out.extend([indices[id], b.end, b.first, b.count as u64]);
            for edges in [&b.pred, &b.succ] {
                out.push(edges.len() as u64);
                out.extend(edges.iter().map(|&n| indices[n]));
            }
        }
    }
}

fn decode(image: &Image<'_>, entries: &[u64]) -> Result<Vec<u64>, Error> {
    if image.rt && (entries.is_empty() || entries.iter().any(|addr| addr & 15 != 0)) {
        return Err(Error::Input);
    }
    let mut jumps = HashSet::new();
    let mut discarded = crate::decoder::Usage::default();
    loop {
        let mut tables = Tables::default();
        let mut keys = Vec::new();
        let mut ids = HashMap::new();
        let mut functions = vec![];
        for &entry in (!image.rt).then_some(&0).into_iter().chain(entries) {
            ids.entry(entry).or_insert_with(|| {
                keys.push(entry);
                keys.len() - 1
            });
        }
        while let Some(&entry) = keys.get(functions.len()) {
            let f = Function::decode(image, entry, &jumps, &mut tables)?;
            for &target in &f.calls {
                ids.entry(target).or_insert_with(|| {
                    keys.push(target);
                    keys.len() - 1
                });
            }
            functions.push(f);
        }
        if !image.rt {
            let old = jumps.len();
            for (&addr, f) in keys.iter().zip(&functions).skip(1) {
                if !f
                    .nodes
                    .iter()
                    .any(|b| b.last(image).is_some_and(|(_, op)| op.code() == RET))
                {
                    jumps.insert(addr);
                }
            }
            if jumps.len() != old {
                // The previous graph is discarded, but the indexing flags
                // already enabled on ShaderDefinitions survive the retry.
                // Stage only affects other features, which are not retained.
                for block in functions.iter().flat_map(|f| &f.nodes) {
                    for i in 0..block.count {
                        let op = image
                            .op(block.first.wrapping_add(i as u64 * SIZE))
                            .ok_or(Error::Input)?;
                        discarded.ampere(0, [op.0 as u64, (op.0 >> 64) as u64]);
                    }
                }
                continue;
            }
        }
        for caller in 0..functions.len() {
            for target in std::mem::take(&mut functions[caller].calls) {
                let callers = &mut functions[ids[&target]].callers;
                if callers.last() != Some(&caller) {
                    callers.push(caller);
                }
            }
        }
        let mut out = vec![
            tables.read as u64,
            discarded.indexed as u64,
            keys.len() as u64,
        ];
        out.extend(keys);
        for function in functions {
            function.write(&mut out);
        }
        return Ok(out);
    }
}

unsafe fn input<'a, T>(ptr: *const T, len: i32) -> Result<&'a [T], Error> {
    if len == 0 {
        return Ok(&[]);
    }
    if len < 0 || ptr.is_null() || !ptr.is_aligned() {
        return Err(Error::Input);
    }
    // SAFETY: The ABI supplies a pinned nonempty array. All T are at
    // most eight bytes and signed 32-bit lengths fit on the arm64 host.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len as usize) })
}

/// Return the number of 64-bit words required. A short span is untouched.
/// # Safety
/// The caller pins the byte buffers, entry array and generated dispatch
/// slots for the call, and supplies a separate writable output span.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_amp_decode(
    code: *const u8,
    code_len: i32,
    start: u64,
    constants: *const u8,
    constant_len: i32,
    slots: *const u16,
    slot_count: i32,
    entries: *const u64,
    entry_count: i32,
    rt: i32,
    output: *mut u64,
    capacity: i32,
) -> i32 {
    if !matches!(rt, 0 | 1)
        || slot_count != SLOTS as i32
        || capacity < 0
        || (capacity != 0 && (output.is_null() || !output.is_aligned()))
    {
        return Error::Input as i32;
    }
    let result = (|| {
        // SAFETY: The four borrowed arrays are pinned by the caller.
        let (code, constants, slots, entries) = unsafe {
            (
                input(code, code_len)?,
                input(constants, constant_len)?,
                input(slots, slot_count)?,
                input(entries, entry_count)?,
            )
        };
        let image = Image {
            code,
            constants,
            start,
            rt: rt != 0,
            slots: slots.try_into().map_err(|_| Error::Input)?,
        };
        decode(&image, entries)
    })();
    let words = match result {
        Ok(words) => words,
        Err(error) => return error as i32,
    };
    if words.len() <= capacity as usize {
        // SAFETY: The separate output span has room for every word.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), output, words.len()) };
    }
    i32::try_from(words.len()).unwrap_or(Error::Input as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};

    const PT: u128 = 7 << 12 | 7 << 87;

    fn transfer(op: u16, offset: i64) -> u128 {
        PT | u128::from(op) | ((offset as u128 & ((1 << 50) - 1)) << 32)
    }

    fn bytes(ops: &[u128]) -> Vec<u8> {
        ops.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn image(code: &[u8]) -> Image<'_> {
        Image {
            code,
            start: 0,
            constants: &[],
            slots: &[0; SLOTS],
            rt: false,
        }
    }

    #[test]
    fn branch_fields_cover_both_words_and_predicates() {
        for offset in [-(1 << 49), -16, -4, 0, 4, 16, (1 << 49) - 4] {
            for guard in 0..16 {
                for secondary in 0..16 {
                    for code in [BRA, BRX, BRXU, CALL, RET, EXIT, KILL, LDC] {
                        let op = Op((transfer(code, offset) & !PT) | guard << 12 | secondary << 87);
                        assert_eq!(op.offset(), offset);
                        let always = guard == 7
                            && match code {
                                BRA | EXIT | KILL => secondary == 7,
                                BRX | BRXU | RET => true,
                                _ => false,
                            };
                        assert_eq!(op.falls_through(false), !always);
                        if code == CALL {
                            assert_eq!(op.falls_through(true), guard != 7);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn call_retries_and_split_loop_emit_exact_graph_words() {
        // The call is a jump to a tail that loops into its own middle.
        // The unreachable fallthrough initially enabled input indexing.
        for n in 1..=256u64 {
            let mut ops = vec![transfer(CALL, 32), PT | 0x526, PT | u128::from(EXIT)];
            ops.extend(std::iter::repeat_n(PT | 0x918, n as usize));
            ops.push(transfer(BRA, -16));
            let code = bytes(&ops);
            let pc = 48 + n * 16;
            let expected = [
                0,
                1,
                1,
                0, // c1, prior indexing, function count and address
                0,
                3,
                0,
                48,
                pc, // callers, block count and sorted addresses
                0,
                16,
                0,
                1,
                0,
                1,
                1,
                1,
                pc,
                48,
                n,
                1,
                0,
                1,
                2,
                2,
                pc + 16,
                pc,
                1,
                2,
                2,
                1,
                1,
                2,
            ];
            let mut out = [u64::MAX; 48];
            let slots = [0; SLOTS];
            let invoke = |out: &mut [u64]| {
                // SAFETY: All nonempty slices are disjoint test buffers.
                unsafe {
                    feo_ryu_amp_decode(
                        code.as_ptr(),
                        code.len() as i32,
                        0,
                        null(),
                        0,
                        slots.as_ptr(),
                        SLOTS as i32,
                        null(),
                        0,
                        0,
                        out.as_mut_ptr(),
                        out.len() as i32,
                    )
                }
            };
            assert_eq!(invoke(&mut out[..6]), expected.len() as i32);
            assert_eq!(out, [u64::MAX; 48]);
            assert_eq!(invoke(&mut out), expected.len() as i32);
            assert_eq!(out[..expected.len()], expected);
            assert_eq!(out[expected.len()], u64::MAX);
        }
    }

    #[test]
    fn indirect_tables_respect_file_boundaries_and_duplicate_targets() {
        for seed in 0..256u128 {
            let uniform = seed & 1 != 0;
            let (load, branch) = if uniform { (ULDC, BRXU) } else { (LDC, BRX) };
            let reg = (seed / 2) & 63;
            let base = seed as usize;
            let mut constants = vec![0; base];
            // Skip an entry naming program start, add a real target,
            // ignore its duplicate, and stop at the next table's base.
            for word in [-48i32, 16, 16, 32, 17] {
                constants.extend(word.to_le_bytes());
            }
            let ldc = PT | u128::from(load) | (reg << 16) | (1 << 54) | (seed << 38);
            let brx = PT | u128::from(branch) | (reg << 24);
            let code = bytes(&[
                ldc,
                PT | 0x802 | (reg << 16),
                brx,
                PT | 0x918,
                ldc + (12 << 38),
                brx,
                PT | u128::from(EXIT),
                PT | 0x918,
                PT | u128::from(EXIT),
            ]);
            let mut slots = [0; SLOTS];
            slots[0x802] = if uniform { GPR } else { UR };
            let mut tables = Tables::default();
            let f = Function::decode(
                &Image {
                    constants: &constants,
                    slots: &slots,
                    ..image(&code)
                },
                0,
                &HashSet::new(),
                &mut tables,
            )
            .unwrap();
            assert_eq!(tables.read, base + 20);
            assert_eq!(f.nodes.len(), 3);
            assert_eq!(f.nodes[0].succ, [1]);
            assert_eq!(f.nodes[1].addr, 64);
            assert_eq!(f.nodes[1].succ, [2]);
            assert_eq!(f.nodes[2].addr, 128);
            slots[0x802] = GPR | UR;
            let mut tables = Tables::default();
            let blocked = Function::decode(
                &Image {
                    constants: &constants,
                    slots: &slots,
                    ..image(&code)
                },
                0,
                &HashSet::new(),
                &mut tables,
            )
            .unwrap();
            assert_eq!((blocked.nodes.len(), tables.read), (1, 0));
        }
    }

    #[test]
    fn invalid_buffers_and_rt_addresses_are_rejected() {
        // SAFETY: Null and negative-length arguments are rejected before use.
        let status = unsafe {
            feo_ryu_amp_decode(
                null(),
                -1,
                0,
                null(),
                0,
                null(),
                SLOTS as i32,
                null(),
                0,
                0,
                null_mut(),
                0,
            )
        };
        assert_eq!(status, Error::Input as i32);
        for (offset, error) in [
            (-32, Error::Overflow),
            (-4, Error::Alignment),
            (16, Error::Missing),
        ] {
            let code = bytes(&[transfer(BRA, offset)]);
            let input = Image {
                rt: true,
                ..image(&code)
            };
            assert_eq!(decode(&input, &[0]), Err(error));
            assert_eq!(decode(&input, &[]), Err(Error::Input));
            assert_eq!(decode(&input, &[4]), Err(Error::Input));
            assert_eq!(decode(&input, &[u64::MAX - 15]), Err(Error::Address));
        }
    }
}
