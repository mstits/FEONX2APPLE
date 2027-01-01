// SPDX-License-Identifier: MIT
//! Bulk ray entry validation and scheduler dispatch from Ryujinx.Graphics.Shader/
//! Translation/{RayTracingControlFlow,RayTracingDriver}.cs in nxnative.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use std::collections::HashMap;

const ANY_HIT: i32 = 5;
const CLOSEST_HIT: i32 = 7;
const CALL: u64 = 0x944;
const BRA: u64 = 0x947;
const RET: u64 = 0x950;

// Preserve which check failed and the original diagnostic order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub(super) enum Error {
    Input = -1,
    Count = 1,
    Helper,
    Block,
    Instruction,
    Unsupported,
    Call,
    Return,
    AnyReturn,
    Direct,
    Overflow,
    Alignment,
    BarrierMove,
    Indirect,
    Transfer,
    Fallthrough,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Event {
    pub(crate) kind: i32,
    pub(crate) flags: i32,
    pub(crate) address: u64,
    pub(crate) lo: u64,
    pub(crate) hi: u64,
}

impl Event {
    fn inside(&self, address: u64) -> bool {
        address & 15 == 0 && address >= self.address && address - self.address < self.lo
    }

    fn direct_target(&self) -> Result<u64, Error> {
        if self.address & 15 != 0 {
            return Err(Error::Direct);
        }
        let next = self.address.checked_add(16).ok_or(Error::Direct)?;
        // Bits 34..82 hold a signed 48-bit word displacement.
        let words = self.lo >> 34 | self.hi << 30;
        let offset = (words as i64) << 16 >> 14;
        let target = next.checked_add_signed(offset).ok_or(Error::Overflow)?;
        if target & 15 != 0 {
            return Err(Error::Alignment);
        }
        Ok(target)
    }

    fn validate_instruction(&self, module: &Self, any_hit: bool) -> Result<(), Error> {
        if !module.inside(self.address) {
            return Err(Error::Instruction);
        }
        if let Some(target) = self.checked_transfer(any_hit)?
            && !module.inside(target)
        {
            return Err(Error::Transfer);
        }
        Ok(())
    }

    fn checked_transfer(&self, any_hit: bool) -> Result<Option<u64>, Error> {
        if self.flags & 1 != 0 {
            return Err(Error::Unsupported);
        }
        // Bits 85..92 select REL/ABS, NOINC/NODEC, the secondary predicate
        // (PT without inversion), and the direct form.
        let mode = (self.hi >> 21) & 0x7f;
        match self.lo & 0xfff {
            CALL if mode != 0b001_1110 => return Err(Error::Call),
            CALL | BRA => return self.direct_target().map(Some),
            RET => {
                let expected_ra = if any_hit { 6 } else { 4 };
                if mode != 0b001_1111
                    || (self.lo >> 24) & 0xff != expected_ra
                    || self.lo >> 32 != 0
                    || self.hi & 0x3ffff != 0
                {
                    return Err(if any_hit {
                        Error::AnyReturn
                    } else {
                        Error::Return
                    });
                }
            }
            0x355 | 0x356 | 0xf55 | 0xf56 => return Err(Error::BarrierMove),
            _ if self.flags & 2 != 0 => return Err(Error::Indirect),
            _ => {}
        }
        Ok(None)
    }

    // The decoder checks a transfer before it has a complete module. The
    // emitter can also request just a call, return or direct target check.
    pub(super) fn transfer(&self, any_hit: bool) -> Result<u64, Error> {
        let opcode = self.lo & 0xfff;
        match self.kind {
            1 if opcode != CALL => Err(Error::Call),
            2 if opcode != RET => Err(if any_hit {
                Error::AnyReturn
            } else {
                Error::Return
            }),
            3 if matches!(opcode, CALL | BRA) => self.direct_target(),
            3 => Err(Error::Direct),
            0..=2 => self
                .checked_transfer(any_hit)
                .map(Option::unwrap_or_default),
            _ => Err(Error::Input),
        }
    }
}

// The program constructor guarantees sorted disjoint module ranges. Entries
// need not be in address order. Functions, blocks, operations and successors
// are streamed in the order visited by the original verifier.
fn decoded(events: &[Event]) -> Result<(), Error> {
    let end = events.partition_point(|e| e.kind == 0);
    let (modules, rest) = events.split_at(end);
    let end = rest.partition_point(|e| e.kind == 1);
    let (entries, code) = rest.split_at(end);
    let count = code.iter().filter(|e| e.kind == 2).count();
    verify(modules, entries, count, code.iter().copied())
}

/// Consume the instruction stream directly from the decoder. Only the
/// module and entry tables require random access during validation.
pub(crate) fn verify(
    modules: &[Event],
    entries: &[Event],
    count: usize,
    code: impl IntoIterator<Item = Event>,
) -> Result<(), Error> {
    if modules.is_empty() || entries.is_empty() {
        return Err(Error::Input);
    }
    if count != entries.len() {
        return Err(Error::Count);
    }
    let stages: HashMap<_, _> = entries.iter().map(|e| (e.address, e.flags)).collect();
    let mut current = None;
    let mut any_hit = false;
    for event in code {
        if event.kind == 2 {
            any_hit = *stages.get(&event.address).ok_or(Error::Helper)? == ANY_HIT;
            let index = modules.partition_point(|m| m.address <= event.address);
            let module = &modules[index.checked_sub(1).ok_or(Error::Input)?];
            if !module.inside(event.address) {
                return Err(Error::Input);
            }
            current = Some(module);
            continue;
        }
        let module = current.ok_or(Error::Input)?;
        match event.kind {
            3 => {
                let end = event.lo;
                if !module.inside(event.address)
                    || event.flags <= 0
                    || end <= event.address
                    || end - module.address > module.lo
                    || end & 15 != 0
                {
                    return Err(Error::Block);
                }
            }
            4 => event.validate_instruction(module, any_hit)?,
            5 if !module.inside(event.address) => return Err(Error::Fallthrough),
            5 => {}
            _ => return Err(Error::Input),
        }
    }
    Ok(())
}

/// Validate all decoded functions in one program. Returns zero on success.
///
/// # Safety
/// The caller pins count initialized, aligned Event records for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_ray_decoded(events: *const Event, count: i32) -> i32 {
    if events.is_null() || count <= 0 {
        return -1;
    }
    // SAFETY: The bridge pins the complete event span until this returns.
    let events = unsafe { std::slice::from_raw_parts(events, count as usize) };
    decoded(events).map_or_else(|error| error as i32, |()| 0)
}

/// Check that a lowered native entry leaves its driver RPC pair untouched.
/// A row is an unmasked IR opcode (0), register source (1) or destination
/// (2). Register operands retain the pinned RegisterType in their top byte.
///
/// # Safety
/// The caller pins count aligned, initialized pairs for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_ray_operations(
    rows: *const [i32; 2],
    count: i32,
    any_hit: i32,
) -> i32 {
    if rows.is_null() || count < 0 || !matches!(any_hit, 0 | 1) {
        return -1;
    }
    // SAFETY: The input span remains pinned, and no pointer escapes.
    let rows = unsafe { std::slice::from_raw_parts(rows, count as usize) };
    operations(rows.iter().copied(), any_hit != 0)
}

pub(crate) fn operations(rows: impl IntoIterator<Item = [i32; 2]>, any_hit: bool) -> i32 {
    let rpc = (1 << 24) | (4 + 2 * i32::from(any_hit));
    for [kind, value] in rows {
        match kind {
            0 if matches!(value, 27 | 57) => return 1, // Call or Discard
            1 | 2 if value & !1 == rpc => return kind + 1,
            0..=2 => {}
            _ => return -1,
        }
    }
    0
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub(super) id: i32,
    pub(super) function: i32,
    pub(super) stage: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Step {
    pub(crate) kind: i32,
    pub(crate) id: i32,
    pub(crate) value: i32,
}

impl Step {
    fn new(kind: i32, id: i32, value: i32) -> Self {
        Self { kind, id, value }
    }
}

// A leaf requires an exact ID match. A split selects the left subtree on
// <= pivot. The two following markers delimit the right side and merge.
fn emit_tree(group: &[Entry], steps: &mut Vec<Step>) {
    if let [entry] = group {
        steps.push(Step::new(0, entry.id, entry.function));
    } else if !group.is_empty() {
        let (left, right) = group.split_at(group.len().div_ceil(2));
        steps.push(Step::new(1, left[left.len() - 1].id, 0));
        emit_tree(left, steps);
        steps.push(Step::new(2, 0, 0));
        emit_tree(right, steps);
        steps.push(Step::new(3, 0, 0));
    }
}

fn emit_group(group: &mut [Entry], vft: bool, steps: &mut Vec<Step>) {
    if !vft {
        group.sort_unstable_by_key(|e| e.id);
        emit_tree(group, steps);
    } else if let Some(max) = group.iter().map(|e| e.id).max() {
        // Keep empty words between sparse IDs. Each dispatch checks its own
        // maximum and bitset even when both use the same VFT.
        let first = steps.len();
        steps.resize(first + (max as usize >> 5) + 1, Step::new(4, max, 0));
        for e in group {
            steps[first + (e.id as usize >> 5)].value |= 1 << (e.id & 31);
        }
    }
}

pub(super) fn dispatch(entries: &[Entry]) -> Vec<Step> {
    let vft = entries.len() > 16 && entries.iter().all(|e| e.function == e.id);
    let (mut hit, mut main): (Vec<_>, Vec<_>) =
        entries.iter().copied().partition(|e| e.stage == ANY_HIT);
    let complex = !hit.is_empty()
        || main
            .iter()
            .filter(|e| e.stage == CLOSEST_HIT)
            .nth(1)
            .is_some();
    let flags = i32::from(!hit.is_empty()) | (i32::from(complex) << 1);
    let mut steps = Vec::with_capacity(if vft { 1 } else { entries.len() * 4 });
    steps.push(Step::default());
    emit_group(&mut main, vft, &mut steps);
    let split = steps.len();
    emit_group(&mut hit, vft, &mut steps);
    steps[0] = Step::new(flags, (split - 1) as i32, (steps.len() - split) as i32);
    steps
}

/// Build both dispatches in one batch. The header contains any-hit and
/// complex-traversal flags followed by the main and any-hit step counts.
/// Returns zero on success or -1 without touching an invalid output.
///
/// # Safety
/// The caller pins disjoint aligned buffers of count readable entries and
/// capacity writable steps until this call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_ray_dispatch(
    entries: *const Entry,
    count: i32,
    output: *mut Step,
    capacity: i32,
) -> i32 {
    if entries.is_null() || output.is_null() || !(1..0x8000).contains(&count) || capacity <= 0 {
        return -1;
    }
    // SAFETY: The bridge holds these entries pinned for this call.
    let entries = unsafe { std::slice::from_raw_parts(entries, count as usize) };
    if entries.iter().any(|e| !(1..0x8000).contains(&e.id)) || !entries.iter().any(|e| e.stage == 0)
    {
        return -1;
    }
    let steps = dispatch(entries);
    if steps.len() > capacity as usize {
        return -1;
    }
    // SAFETY: The size check and caller contract cover all emitted steps.
    unsafe { output.copy_from_nonoverlapping(steps.as_ptr(), steps.len()) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: i32, flags: i32, address: u64, lo: u64, hi: u64) -> Event {
        Event {
            kind,
            flags,
            address,
            lo,
            hi,
        }
    }

    #[test]
    fn early_transfer_checks_distinguish_required_forms_and_direct_targets() {
        for i in 0..512u64 {
            let address = 0x10000 + i * 16;
            let displacement = (i as i64 - 256) * 4;
            let bits = (displacement as u64) & 0xffff_ffff_ffff;
            let mut call = event(
                1,
                0,
                address,
                CALL | (bits << 34),
                (bits >> 30) | (30 << 21),
            );
            let target = (address as i64 + 16 + displacement * 4) as u64;
            assert_eq!(call.transfer(false), Ok(target));
            call.hi ^= 1 << (21 + i % 7);
            assert_eq!(call.transfer(false), Err(Error::Call));
            call.kind = 3;
            assert_eq!(call.transfer(false), Ok(target));
            let mut ret = event(2, 0, address, RET | ((4 + 2 * (i % 2)) << 24), 31 << 21);
            assert_eq!(ret.transfer(i % 2 == 1), Ok(0));
            ret.hi ^= 1 << (i % 18);
            assert_eq!(
                ret.transfer(i % 2 == 1),
                Err(if i % 2 == 1 {
                    Error::AnyReturn
                } else {
                    Error::Return
                })
            );
        }
    }

    fn program(op: Event, stage: i32) -> [Event; 6] {
        [
            event(0, 0, 0, 0x100, 0),
            event(1, stage, 0x10, 0, 0),
            event(2, 0, 0x10, 0, 0),
            event(3, 1, 0x10, 0x20, 0),
            op,
            event(5, 0, 0xf0, 0, 0),
        ]
    }

    fn verify(events: &[Event]) -> i32 {
        // SAFETY: The slice supplies the pointer and exact count.
        unsafe { feo_ryu_ray_decoded(events.as_ptr(), events.len() as i32) }
    }

    #[test]
    fn transfer_modes_and_register_pair() {
        for stage in [0, ANY_HIT, CLOSEST_HIT, 8] {
            let ra = if stage == ANY_HIT { 6 } else { 4 };
            let ret_error = if stage == ANY_HIT {
                Error::AnyReturn
            } else {
                Error::Return
            };
            for mode in 0..128 {
                let call = event(4, 2, 0x10, CALL, mode << 21);
                let ret = event(4, 2, 0x10, RET | (ra << 24), mode << 21);
                assert_eq!(
                    verify(&program(call, stage)),
                    if mode == 30 { 0 } else { Error::Call as i32 }
                );
                assert_eq!(
                    verify(&program(ret, stage)),
                    if mode == 31 { 0 } else { ret_error as i32 }
                );
            }
            for bit in 24..82 {
                let raw = (31u128 << 85) | ((ra as u128) << 24) | RET as u128;
                let raw = raw ^ (1u128 << bit);
                let ret = event(4, 2, 0x10, raw as u64, (raw >> 64) as u64);
                assert_eq!(verify(&program(ret, stage)), ret_error as i32);
            }
        }
    }

    #[test]
    fn checked_signed_transfers_and_error_order() {
        for address in [0, 16, 0x1000, u64::MAX - 31, u64::MAX - 15] {
            for words in [-(1i64 << 47), -128, -4, -1, 0, 1, 4, 8, (1i64 << 47) - 4] {
                let op = event(
                    4,
                    2,
                    address,
                    BRA | ((words as u64) << 34),
                    ((words as u64) >> 30) & 0x3ffff,
                );
                let wide = i128::from(address) + 16 + i128::from(words) * 4;
                let target = if address.checked_add(16).is_none() {
                    Err(Error::Direct)
                } else if let Ok(value) = u64::try_from(wide) {
                    if value & 15 == 0 {
                        Ok(value)
                    } else {
                        Err(Error::Alignment)
                    }
                } else {
                    Err(Error::Overflow)
                };
                assert_eq!(op.direct_target(), target);
            }
        }
        let mut events = program(event(4, 2, 0x10, BRA | (56 << 34), 0), 0);
        events[5].address = 0x100;
        assert_eq!(verify(&events), Error::Transfer as i32);
        events[4].lo = BRA;
        assert_eq!(verify(&events), Error::Fallthrough as i32);
        events[4].lo = 0x355;
        assert_eq!(verify(&events), Error::BarrierMove as i32);
        events[4].flags = 1;
        assert_eq!(verify(&events), Error::Unsupported as i32);
        events[4].address = 1;
        assert_eq!(verify(&events), Error::Instruction as i32);
        events[3].flags = 0;
        assert_eq!(verify(&events), Error::Block as i32);
        events[2].address = 0;
        assert_eq!(verify(&events), Error::Helper as i32);
        assert_eq!(verify(&events[..2]), Error::Count as i32);
    }

    #[test]
    fn ordered_operation_effects_ignore_other_register_banks() {
        let check = |rows: &[[i32; 2]], hit: i32| {
            // SAFETY: The rows are initialized and valid throughout the call.
            unsafe { feo_ryu_ray_operations(rows.as_ptr(), rows.len() as i32, hit) }
        };
        for hit in 0..=1 {
            for bank in 0..6 {
                for index in 0..256 {
                    let packed = (bank << 24) | index;
                    let reserved = bank == 1 && (4 + 2 * hit..=5 + 2 * hit).contains(&index);
                    for kind in 1..=2 {
                        let rows = [[0, 27 | 65536], [kind, packed], [0, 57]];
                        assert_eq!(check(&rows, hit), if reserved { kind + 1 } else { 1 });
                        assert_eq!(check(&rows[..2], hit), if reserved { kind + 1 } else { 0 });
                    }
                }
            }
            assert_eq!(check(&[[0, 27], [1, 0]], hit), 1);
        }
    }

    // Parse the native plan as a consumer would. Check every direct call,
    // the branch pivot against its emitted leaves and both subtree sizes.
    fn parse_tree(steps: &mut &[Step], leaves: &mut Vec<(i32, i32)>) {
        let first = steps[0];
        *steps = &steps[1..];
        if first.kind == 0 {
            leaves.push((first.id, first.value));
            return;
        }
        assert_eq!(first.kind, 1);
        let start = leaves.len();
        parse_tree(steps, leaves);
        let split = leaves.len();
        assert_eq!(leaves[split - 1].0, first.id);
        assert_eq!(steps[0].kind, 2);
        *steps = &steps[1..];
        parse_tree(steps, leaves);
        let left = split - start;
        let right = leaves.len() - split;
        assert!(left == right || left == right + 1);
        assert_eq!(steps[0].kind, 3);
        *steps = &steps[1..];
    }

    #[test]
    fn dispatch_threshold_sparse_ids_and_nested_splits() {
        for round in 0..512 {
            let count = 1 + round % 81;
            let identity = round % 3 != 0;
            let mut entries: Vec<_> = (0..count)
                .map(|i| {
                    let id = if i == count - 1 && round % 7 == 2 {
                        32767
                    } else {
                        1 + i * (round % 37 + 1)
                    };
                    let function = if identity { id } else { id + 17 };
                    let stage = if i == 0 {
                        0
                    } else if round % 5 != 0 && i % 3 == 0 {
                        5
                    } else if round % 4 == 0 {
                        7
                    } else {
                        8
                    };
                    Entry {
                        id,
                        function,
                        stage,
                    }
                })
                .collect();
            entries.reverse();
            let steps = dispatch(&entries);
            let any = entries.iter().any(|e| e.stage == 5);
            let closest = entries.iter().filter(|e| e.stage == 7).count();
            assert_eq!(
                steps[0].kind,
                if any {
                    3
                } else if closest > 1 {
                    2
                } else {
                    0
                }
            );
            let (main, hit) = steps[1..].split_at(steps[0].id as usize);
            assert_eq!(hit.len(), steps[0].value as usize);
            for (group, mut plan) in [(false, main), (true, hit)] {
                let mut expected: Vec<_> = entries
                    .iter()
                    .filter(|e| (e.stage == 5) == group)
                    .map(|e| (e.id, e.function))
                    .collect();
                expected.sort_unstable();
                if expected.is_empty() {
                    assert!(plan.is_empty());
                } else if count > 16 && identity {
                    let max = expected.last().unwrap().0;
                    let mut bits = vec![0u32; (max / 32 + 1) as usize];
                    for (id, _) in expected {
                        bits[(id / 32) as usize] |= 1 << (id % 32);
                    }
                    assert_eq!(plan.len(), bits.len());
                    for (step, mask) in plan.iter().zip(bits) {
                        assert_eq!(*step, Step::new(4, max, mask as i32));
                    }
                } else {
                    let mut leaves = Vec::new();
                    parse_tree(&mut plan, &mut leaves);
                    assert!(plan.is_empty());
                    assert_eq!(leaves, expected);
                }
            }
        }
    }

    #[test]
    fn abi_and_guarded_plan_capacity() {
        assert_eq!(size_of::<Event>(), 32);
        assert_eq!(size_of::<Entry>(), 12);
        assert_eq!(size_of::<Step>(), 12);
        let entries = [
            Entry {
                id: 1,
                function: 2,
                stage: 0,
            },
            Entry {
                id: 2,
                function: 1,
                stage: 5,
            },
        ];
        let sentinel = Step::new(-1, -1, -1);
        let mut buf = [sentinel; 5];
        for capacity in [-1, 0, 1, 2, 3] {
            // SAFETY: The supplied interior span holds up to three steps.
            let rc = unsafe {
                feo_ryu_ray_dispatch(entries.as_ptr(), 2, buf[1..].as_mut_ptr(), capacity)
            };
            if capacity < 3 {
                assert_eq!(rc, -1);
                assert_eq!(buf, [sentinel; 5]);
            } else {
                assert_eq!(rc, 0);
                assert_eq!(
                    buf,
                    [
                        sentinel,
                        Step::new(3, 1, 1),
                        Step::new(0, 1, 2),
                        Step::new(0, 2, 1),
                        sentinel
                    ]
                );
            }
        }
    }
}
