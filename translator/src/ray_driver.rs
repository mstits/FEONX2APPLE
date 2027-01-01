// SPDX-License-Identifier: MIT
//! Ray tracing program layout, native input validation and driver assembly.
//! Adapted from RayTracingProgram.cs and RayTracingDriver.cs in nxnative.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::{ray_control, ray_hit};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char};
use std::{ptr, slice};

type Result<T> = std::result::Result<T, &'static CStr>;

// Pinned sequential record structs. The last four bytes of a Move contain
// either padding or the managed IsHigh flag, irrelevant to validation.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub(crate) address: u64,
    pub(crate) id: i32,
    pub(crate) owner: i32,
    pub(crate) stage: i32,
    pub(crate) frame: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Module {
    pub(crate) address: u64,
    pub(crate) length: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Move {
    pub(crate) address: u64,
    pub(crate) low: u64,
    pub(crate) target: i32,
}

const _: () = {
    assert!(size_of::<Entry>() == 24);
    assert!(size_of::<Module>() == 16);
    assert!(size_of::<Move>() == 24);
    assert!(size_of::<ray_control::Step>() == size_of::<[i32; 3]>());
    assert!(align_of::<ray_control::Step>() == align_of::<[i32; 3]>());
};

const CORE: i32 = 0x140;
const DESCRIPTORS: i32 = 0x1430;
const BANK_SIZE: i32 = 0x10000;
const IMAGE_CLASS_BASE: i32 = 16;
const MEMBERSHIP_BASE: i32 = IMAGE_CLASS_BASE + 8;

pub(crate) fn layout(
    [core, descriptors, stack, targets, _]: [i32; 5],
    entries: &[Entry],
    modules: &mut [Module],
    logical: Option<&[Move]>,
    rodata: &[Move],
) -> Result<[i32; 5]> {
    if !(0..=BANK_SIZE - CORE).contains(&core)
        || core & 63 != 0
        || !(0..=BANK_SIZE - DESCRIPTORS).contains(&descriptors)
        || descriptors & 15 != 0
        || (core < descriptors + DESCRIPTORS && descriptors < core + CORE)
    {
        return Err(c"RT runtime resources need aligned, disjoint constant-bank extents.");
    }
    if !(0..=BANK_SIZE).contains(&stack) || !(0..=2048).contains(&targets) {
        return Err(c"Invalid RT native stack or rodata target count.");
    }
    let Some(logical) = logical.filter(|_| !entries.is_empty() && !modules.is_empty()) else {
        return Err(c"A ray-tracing program needs entry points and bounded code modules.");
    };
    modules.sort_unstable_by_key(|m| m.address);
    for m in &*modules {
        if m.address & 15 != 0
            || m.length <= 0
            || m.length & 15 != 0
            || m.address.checked_add(m.length as u64).is_none()
        {
            return Err(c"Unaligned, empty or overflowing RT code module.");
        }
    }
    if modules
        .windows(2)
        .any(|w| w[0].address + w[0].length as u64 > w[1].address)
    {
        return Err(c"RT code modules overlap.");
    }
    let inside = |address: u64| {
        let next = modules.partition_point(|m| m.address <= address);
        address & 15 == 0
            && next != 0
            && address - modules[next - 1].address < modules[next - 1].length as u64
    };
    let mut ids = HashMap::with_capacity(entries.len());
    let mut addresses = HashSet::with_capacity(entries.len());
    let mut max_id = 0;
    let mut frames = [-1, 0];
    for entry in entries {
        if !inside(entry.address)
            || !(1..0x8000).contains(&entry.id)
            || ids.insert(entry.id, entry).is_some()
            || !addresses.insert(entry.address)
            || !(0..=BANK_SIZE).contains(&entry.frame)
            || !matches!(entry.stage, 0 | 5 | 7 | 8)
        {
            return Err(c"Invalid or duplicate RT entry point.");
        }
        max_id = max_id.max(entry.id);
        let frame = &mut frames[usize::from(entry.stage != 0)];
        *frame = (*frame).max(entry.frame);
    }
    for entry in entries {
        if !ids.get(&entry.owner).is_some_and(|owner| {
            owner.owner == owner.id
                && owner.stage == entry.stage
                && owner.frame == entry.frame
                && (entry.owner == entry.id || entry.stage == 0)
        }) {
            return Err(c"Invalid RT primary/continuation ownership.");
        }
    }
    // A valid continuation always has a primary of the same stage.
    if frames[0] < 0 {
        return Err(c"An RT program has no ray-generation entry.");
    }
    addresses.clear();
    let mut valid = |m: &Move| {
        inside(m.address)
            && m.low <= u32::MAX as u64
            && matches!(m.low & 0xfff, 0x802 | 0x882)
            && addresses.insert(m.address)
    };
    for m in logical {
        if !valid(m) || !ids.contains_key(&m.target) {
            return Err(c"Unsupported or duplicate logical-ID MOV relocation.");
        }
    }
    for m in rodata {
        if !valid(m) || !(0..targets).contains(&m.target) {
            return Err(c"Unsupported or duplicate rodata MOV relocation.");
        }
    }
    // One membership bit per logical ID. The depth-one scheduler needs
    // space for one raygen and one callback, with a separate native stack.
    let ro_base = MEMBERSHIP_BASE + max_id / 32 + 1;
    let words = (ro_base + targets * 2 + 3) & !3;
    let continuation = ((frames[0] + frames[1]).max(32) + 31) & !31;
    let stack = (stack + 31) & !31;
    let local = continuation + stack;
    if local > BANK_SIZE {
        return Err(c"RT continuation arena exceeds 64 KiB.");
    }
    Ok([ro_base, words, continuation, stack, local])
}

// The managed bridge passes references to the first bytes of array data,
// including null for an absent or zero-length array.
unsafe fn rows<'a, T>(data: *const T, count: i32) -> Option<&'a [T]> {
    if count == 0 {
        Some(&[])
    } else if count < 0 || data.is_null() {
        None
    } else {
        // SAFETY: Caller pins count records for this borrow.
        Some(unsafe { slice::from_raw_parts(data, count as usize) })
    }
}

/// Validate a snapshot and sort its module ranges. A null result means
/// success. Error strings are static UTF-8 and need no release.
///
/// # Safety
/// The caller pins disjoint arrays of the specified record counts plus
/// five writable config words. Modules is writable. A logical count of
/// -1 denotes a missing required list, distinct from an empty one.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_ray_program(
    config: *mut [i32; 5],
    entries: *const Entry,
    entry_count: i32,
    modules: *mut Module,
    module_count: i32,
    logical: *const Move,
    logical_count: i32,
    rodata: *const Move,
    rodata_count: i32,
) -> *const c_char {
    const INVALID: &CStr = c"A ray-tracing program needs entry points and bounded code modules.";
    if config.is_null() || module_count < 0 || (module_count > 0 && modules.is_null()) {
        return INVALID.as_ptr();
    }
    // SAFETY: Each input is borrowed only while its array remains pinned.
    let (config, entries, modules, logical, rodata) = unsafe {
        (
            &mut *config,
            rows(entries, entry_count),
            if module_count == 0 {
                &mut [][..]
            } else {
                slice::from_raw_parts_mut(modules, module_count as usize)
            },
            rows(logical, logical_count),
            rows(rodata, rodata_count),
        )
    };
    let (Some(entries), Some(rodata)) = (entries, rodata) else {
        return INVALID.as_ptr();
    };
    match layout(*config, entries, modules, logical, rodata) {
        Ok(result) => {
            *config = result;
            ptr::null()
        }
        Err(error) => error.as_ptr(),
    }
}

// The bridge numbers only the operands reachable from load indices. Each
// definition records its operand type, literal or instruction, and up to
// two source IDs. Evaluate shared expressions once, without host recursion.
type Row = [i32; 4];
const CONSTANT: i32 = 1;
const LOCAL: i32 = 4;
const ADD: i32 = 2;
const AND: i32 = 20;
const OR: i32 = 23;
const COPY: i32 = 53;
const SHL: i32 = 104;
const SHR: i32 = 106;
const SUB: i32 = 114;

#[derive(Clone, Copy)]
enum Value {
    New,
    Visiting,
    Known(u32),
}

struct Constants<'a> {
    nodes: &'a [Row],
    values: Vec<Value>,
    stack: Vec<(i32, bool)>,
}

impl Constants<'_> {
    fn known(&self, id: i32) -> Option<u32> {
        match *self.values.get(id as usize)? {
            Value::Known(value) => Some(value),
            _ => None,
        }
    }

    fn evaluate(&mut self, root: i32) -> Option<u32> {
        self.stack.push((root, false));
        while let Some((id, finish)) = self.stack.pop() {
            let index = id as usize;
            let &[kind, op, left, right] = self.nodes.get(index)?;
            match self.values[index] {
                Value::Known(_) => continue,
                Value::Visiting if !finish => return None,
                _ => {}
            }
            if kind == CONSTANT {
                self.values[index] = Value::Known(op as u32);
            } else if kind != LOCAL {
                return None;
            } else if !finish {
                self.values[index] = Value::Visiting;
                self.stack.push((id, true));
                if op != COPY {
                    self.stack.push((right, false));
                }
                self.stack.push((left, false));
            } else {
                let a = self.known(left)?;
                let result = match op {
                    COPY => a,
                    ADD => a.wrapping_add(self.known(right)?),
                    SUB => a.wrapping_sub(self.known(right)?),
                    AND => a & self.known(right)?,
                    OR => a | self.known(right)?,
                    SHL => a.wrapping_shl(self.known(right)?),
                    SHR => a.wrapping_shr(self.known(right)?),
                    _ => return None,
                };
                self.values[index] = Value::Known(result);
            }
        }
        self.known(root)
    }
}

pub(crate) fn inputs(
    [bank3, bank0, core, descriptors, ro_base, targets]: [i32; 6],
    reads: &[Row],
    nodes: &[Row],
    slots: &mut u32,
) -> Result<()> {
    if bank3 < 5 || bank0 < 5 || bank3 == bank0 {
        return Err(c"Native constant banks overlap reserved ray-tracing bindings.");
    }
    const RESOURCE: &CStr = c"Unsupported native runtime constant-bank resource.";
    const DYNAMIC: &CStr = c"Unsupported dynamic native runtime-resource-bank read.";
    let mut constants = Constants {
        nodes,
        values: vec![Value::New; nodes.len()],
        stack: vec![],
    };
    let core = u64::from(core as u32);
    let descriptors = u64::from(descriptors as u32);
    let ro_base = u64::from(ro_base as u32);
    let ro_end = ro_base + u64::from(targets as u32) * 2;
    for &[kind, binding, vector, component] in reads {
        let (bank, offset) = match kind {
            // A packed constant-buffer operand uses the top five bits
            // for the slot and the low 27 for the word offset.
            0 => (
                binding as u32 >> 27,
                u64::from(binding as u32 & 0x07ff_ffff) * 4,
            ),
            1 => {
                let vector = constants.evaluate(vector).ok_or(DYNAMIC)?;
                let component = constants
                    .evaluate(component)
                    .filter(|&c| c < 4)
                    .ok_or(DYNAMIC)?;
                let word = u64::from(vector) * 4 + u64::from(component);
                if binding == 2 {
                    // Generated SUST image classes and rodata addresses
                    // are explicit driver parameters, never native LDCs.
                    let images = IMAGE_CLASS_BASE as u64..MEMBERSHIP_BASE as u64;
                    let rodata = ro_base..ro_end;
                    if !images.contains(&word) && !rodata.contains(&word) {
                        return Err(c"Unsupported generated native parameter input.");
                    }
                    continue;
                }
                if binding == bank0 {
                    (0, word * 4)
                } else if binding == bank3 {
                    (3, word * 4)
                } else {
                    return Err(RESOURCE);
                }
            }
            _ => return Err(RESOURCE),
        };
        match bank {
            0 if matches!(offset, 0x20 | 0x28) => {}
            0 => return Err(c"Unsupported native c0 input beyond local-memory window base (0x20) and cursor (0x28)."),
            3 => {
                if !(core..core + CORE as u64).contains(&offset)
                    && !(descriptors..descriptors + DESCRIPTORS as u64).contains(&offset) {
                    return Err(c"Native c3 input is outside its metadata-owned runtime resources.");
                }
                let first = descriptors + 0x430 + 0x668;
                if (first..first + 32 * 8).contains(&offset) {
                    *slots |= 1 << ((offset - first) / 8);
                }
            }
            _ => return Err(c"Unsupported native runtime constant bank."),
        }
    }
    Ok(())
}

/// Consume the whole native input stream in source order. Preserve all
/// slots observed before a rejected load, as in the managed driver.
///
/// # Safety
/// The caller pins six configuration words, count rows (reads followed
/// by operand definitions) and a disjoint writable slot mask.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_ray_inputs(
    config: *const [i32; 6],
    data: *const Row,
    count: i32,
    reads: i32,
    slots: *mut u32,
) -> *const c_char {
    const INVALID: &CStr = c"Unsupported native runtime constant-bank resource.";
    if config.is_null() || slots.is_null() || !(0..=count).contains(&reads) {
        return INVALID.as_ptr();
    }
    // SAFETY: These pinned buffers live for the whole call.
    let Some(data) = (unsafe { rows(data, count) }) else {
        return INVALID.as_ptr();
    };
    let (reads, nodes) = data.split_at(reads as usize);
    let mut mask = 0;
    // SAFETY: The caller provides six initialized words.
    let result = inputs(unsafe { *config }, reads, nodes, &mut mask);
    // SAFETY: The output is disjoint and writable on either path.
    unsafe { slots.write(mask) };
    result.map_or_else(CStr::as_ptr, |()| ptr::null())
}

/// Dispatch and emit using one snapshot of the managed entry list. The
/// exact-sized tree or bitmap stays native for the duration of the call.
///
/// # Safety
/// The caller pins seven parameter words, count four-word entries and a
/// disjoint pointer slot. Release the result once with feo_ryu_ray_release.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_ray_driver(
    params: *const [i32; 7],
    entries: *const Row,
    count: i32,
    output: *mut *mut i32,
) -> i32 {
    if params.is_null() || entries.is_null() || output.is_null() || !(1..0x8000).contains(&count) {
        return -1;
    }
    // SAFETY: The managed array is pinned for the entire call.
    let entries = unsafe { slice::from_raw_parts(entries, count as usize) };
    let mut jobs = Vec::with_capacity(entries.len());
    let mut stages = Vec::with_capacity(entries.len());
    for &[id, owner, stage, function] in entries {
        if !(1..0x8000).contains(&id) {
            return -1;
        }
        jobs.push(ray_control::Entry {
            id,
            function,
            stage,
        });
        stages.push([id, owner, stage]);
    }
    if !jobs.iter().any(|e| e.stage == 0) {
        return -1;
    }
    let steps = ray_control::dispatch(&jobs);
    // SAFETY: Step is repr(C) with three i32 fields. Both native vectors
    // remain live until the scheduler has copied the resulting operations.
    unsafe {
        ray_hit::driver::feo_ryu_ray_schedule(
            params,
            stages.as_ptr(),
            count,
            steps.as_ptr().cast(),
            steps.len() as i32,
            output,
        )
    }
}

/// Share the bulk verifier's transfer rules with the early decoder and
/// emitter. Ordinary non-transfer instructions stay on the managed fast path.
///
/// # Safety
/// The caller pins an event with the requested check kind and an independent
/// writable result word. A target is meaningful only for direct transfers.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_ray_transfer(
    event: *const ray_control::Event,
    any_hit: i32,
    target: *mut u64,
) -> i32 {
    if event.is_null() || target.is_null() || !matches!(any_hit, 0 | 1) {
        return -1;
    }
    // SAFETY: The input and output are disjoint and pinned for this call.
    match unsafe { &*event }.transfer(any_hit != 0) {
        Err(error) => error as i32,
        Ok(address) => {
            unsafe { target.write(address) };
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_modules_ownership_moves_and_stack_layout() {
        for n in 0..512 {
            let id = 1 + (n * 127) % 32765;
            let mut entries = [
                Entry {
                    address: 16,
                    id,
                    owner: id,
                    stage: 0,
                    frame: n,
                },
                Entry {
                    address: 32,
                    id: id + 1,
                    owner: id,
                    stage: 0,
                    frame: n,
                },
                Entry {
                    address: 96,
                    id: id + 2,
                    owner: id + 2,
                    stage: [5, 7, 8][n as usize % 3],
                    frame: 3 * n,
                },
            ];
            let mut modules = [
                Module {
                    address: 96,
                    length: 16,
                },
                Module {
                    address: 16,
                    length: 48,
                },
            ];
            let logical = [Move {
                address: 16,
                low: 0xff00_0882,
                target: id + 1,
            }];
            let mut rodata = [Move {
                address: 48,
                low: 0x802,
                target: n,
            }];
            let config = [0, CORE + n * 16, n * 7, n + 1, 0];
            let result = layout(config, &entries, &mut modules, Some(&logical), &rodata).unwrap();
            assert_eq!(modules[0].address, 16);
            let base = 25 + (id + 2) / 32;
            let continuation = ((4 * n + 31) / 32).max(1) * 32;
            let stack = (7 * n + 31) / 32 * 32;
            assert_eq!(
                result,
                [
                    base,
                    (base + 2 * n + 5) / 4 * 4,
                    continuation,
                    stack,
                    continuation + stack
                ]
            );
            rodata[0].address = logical[0].address;
            assert_eq!(
                layout(config, &entries, &mut modules, Some(&logical), &rodata),
                Err(c"Unsupported or duplicate rodata MOV relocation.")
            );
            entries[1].owner = id + 2;
            assert_eq!(
                layout(config, &entries, &mut modules, Some(&logical), &rodata),
                Err(c"Invalid RT primary/continuation ownership.")
            );
        }
    }

    #[test]
    fn banks_and_load_indices_preserve_the_first_error_and_prior_slots() {
        for n in 0..512 {
            let descriptor = CORE + n * 16;
            let config = [7, 8, 0, descriptor, 25, 2];
            let first = (descriptor + 0xa98) / 4;
            let word = first + (n * 23 % 64);
            let mut data = [
                [0, (3 << 27) | (first + 62), 0, 0],
                [1, 7, 0, 4],
                [1, 2, 5, 6],
                [LOCAL, COPY, 1, -1],
                [LOCAL, ADD, 2, 3],
                [CONSTANT, (word / 4) ^ i32::MIN, -1, -1],
                [CONSTANT, i32::MIN, -1, -1],
                [CONSTANT, word & 3, -1, -1],
                [CONSTANT, 6, -1, -1],
                [CONSTANT, 1, -1, -1],
            ];
            let check = |data: &[Row]| {
                let mut mask = 0;
                // SAFETY: All rows and config words live through the call.
                let error = unsafe {
                    feo_ryu_ray_inputs(&config, data.as_ptr(), data.len() as i32, 3, &mut mask)
                };
                let message = if error.is_null() {
                    None
                } else {
                    // SAFETY: Diagnostics are static C strings.
                    Some(unsafe { CStr::from_ptr(error) })
                };
                (mask, message)
            };
            let expected = (1 << 31) | (1 << ((word - first) / 2));
            assert_eq!(check(&data), (expected, None));
            data[9][1] = 0; // membership word, neither rodata nor image class
            assert_eq!(
                check(&data),
                (
                    expected,
                    Some(c"Unsupported generated native parameter input.")
                )
            );
            data[3][2] = 0; // cyclic definition encountered first
            assert_eq!(
                check(&data),
                (
                    1 << 31,
                    Some(c"Unsupported dynamic native runtime-resource-bank read.")
                )
            );
        }
    }

    #[test]
    fn deep_shared_constant_graph_and_cycle() {
        let mut nodes: Vec<Row> = (0..65536).map(|i| [LOCAL, COPY, i + 1, -1]).collect();
        nodes[0] = [LOCAL, AND, 1, 1];
        nodes.push([CONSTANT, -1, -1, -1]);
        for expected in [Some(u32::MAX), None] {
            let mut values = Constants {
                nodes: &nodes,
                values: vec![Value::New; nodes.len()],
                stack: vec![],
            };
            assert_eq!(values.evaluate(0), expected);
            nodes[65536] = [LOCAL, COPY, 0, -1];
        }
    }

    #[test]
    fn single_snapshot_matches_separate_dispatch_and_schedule() {
        let params = [3, 15, 12, 0x1800, 336, 65632, 65568];
        for n in 0..256 {
            let count = n % 37 + 1;
            let rows: Vec<_> = (0..count)
                .map(|i| {
                    let id = 1 + i * (n + 1);
                    let stage = if i == 0 {
                        0
                    } else {
                        [0, 5, 7, 8][(i + n) as usize % 4]
                    };
                    [
                        id,
                        if stage == 0 { 1 } else { id },
                        stage,
                        if n % 2 == 0 { id } else { i + 1 },
                    ]
                })
                .collect();
            let dispatch: Vec<_> = rows
                .iter()
                .map(|&[id, _, stage, function]| ray_control::Entry {
                    id,
                    stage,
                    function,
                })
                .collect();
            let stages: Vec<_> = rows
                .iter()
                .map(|&[id, owner, stage, _]| [id, owner, stage])
                .collect();
            let mut plan = vec![ray_control::Step::default(); 2049];
            let mut expected = ptr::null_mut();
            let mut actual = ptr::null_mut();
            // SAFETY: The reference uses the previous bridge's two calls.
            // Buffers remain disjoint and are released at their original sizes.
            unsafe {
                assert_eq!(
                    ray_control::feo_ryu_ray_dispatch(
                        dispatch.as_ptr(),
                        count,
                        plan.as_mut_ptr(),
                        plan.len() as i32
                    ),
                    0
                );
                let len = ray_hit::driver::feo_ryu_ray_schedule(
                    &params,
                    stages.as_ptr(),
                    count,
                    plan.as_ptr().cast(),
                    plan.len() as i32,
                    &mut expected,
                );
                assert!(len > 2);
                assert_eq!(
                    feo_ryu_ray_driver(&params, rows.as_ptr(), count, &mut actual),
                    len
                );
                assert_eq!(
                    slice::from_raw_parts(expected, len as usize),
                    slice::from_raw_parts(actual, len as usize)
                );
                ray_hit::driver::feo_ryu_ray_release(expected, len);
                ray_hit::driver::feo_ryu_ray_release(actual, len);
            }
        }
    }
}
