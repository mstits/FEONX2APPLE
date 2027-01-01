// SPDX-License-Identifier: MIT
//! Ampere write barriers and graphics output initialization.
//! Adapted from nxnative Translator.cs and Ryujinx Team and Contributors.
//!
//! A variable-latency instruction writes temporary registers until a wait
//! publishes the result. Schedule the whole basic block in one pass. The
//! managed caller retains references to its original operations and operands.
//! A register slot may be recycled while the earlier operand object is still
//! live in the IR, so edits refer to issue rows, separate from slot numbers.

use std::slice;

const BARRIERS: usize = 6;
const WAIT_ALL: i32 = 0x3f;
const GUARDED: i32 = 1 << 9;
const FLUSH: i32 = 1 << 10;
const END: i32 = i32::MAX;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Edit {
    pub(crate) at: i32,
    pub(crate) register: i32,
    pub(crate) value: i32,
    pub(crate) guard: i32,
    pub(crate) issue: i32,
}

#[derive(Default)]
pub(crate) struct Scoreboard {
    pending: [Vec<Edit>; BARRIERS],
    free: Vec<i32>,
    next: i32,
    edits: Vec<Edit>,
    writes: Vec<(i32, i32)>,
}

impl Scoreboard {
    fn slot(&mut self) -> Option<i32> {
        if let Some(id) = self.free.pop() {
            Some(id)
        } else {
            let index = self.next;
            self.next = index.checked_add(1)?;
            Some(index)
        }
    }

    fn commit(&mut self, at: i32, mask: i32) {
        for (i, queue) in self.pending.iter_mut().enumerate() {
            if mask & (1 << i) == 0 {
                continue;
            }
            for entry in queue.drain(..) {
                self.edits.push(Edit { at, ..entry });
                if entry.guard >= 0 {
                    self.free.push(entry.guard);
                }
                self.free.push(entry.value);
            }
        }
    }

    fn cancel(&mut self, register: i32) {
        for queue in &mut self.pending {
            queue.retain(|entry| {
                if entry.register != register {
                    return true;
                }
                // Overwrites release in the opposite order from a wait.
                self.free.push(entry.value);
                if entry.guard >= 0 {
                    self.free.push(entry.guard);
                }
                false
            });
        }
    }

    fn issue(&mut self, control: i32, at: i32, operands: &mut [i32]) -> Option<()> {
        let barrier = ((control >> 6) & 7) as usize;
        if barrier >= BARRIERS {
            return operands.is_empty().then_some(());
        }
        self.writes.clear();
        // Allocate every destination before allocating guards or releasing
        // earlier writes. Hardware register order in the IR is significant.
        for &register in operands.iter() {
            if register >= 0 && !self.writes.iter().any(|&(key, _)| key == register) {
                let slot = self.slot()?;
                self.writes.push((register, slot));
            }
        }
        let base = self.edits.len();
        for i in 0..self.writes.len() {
            let (register, value) = self.writes[i];
            let guard = if control & GUARDED != 0 {
                self.slot()?
            } else {
                // A guarded write may be skipped, so only an unconditional
                // write can supersede all older writes to this register.
                self.cancel(register);
                -1
            };
            let issue = i32::try_from(self.edits.len()).ok()?;
            let edit = Edit {
                at,
                register,
                value,
                guard,
                issue,
            };
            self.pending[barrier].push(edit);
            self.edits.push(Edit { issue: -1, ..edit });
        }
        for id in operands {
            let register = if *id < 0 { !*id } else { *id };
            *id = self
                .writes
                .iter()
                .position(|&(key, _)| key == register)
                .map_or(-1, |index| (base + index) as i32);
        }
        Some(())
    }

    pub(crate) fn plan(mut self, mut words: &mut [i32]) -> Option<Vec<Edit>> {
        let mut last = 0;
        while !words.is_empty() {
            let (header, rest) = words.split_first_chunk_mut::<4>()?;
            let [before, issue, control, count] = *header;
            if before < last || issue < before || issue == END || control & !2047 != 0 {
                return None;
            }
            let (operands, tail) = rest.split_at_mut_checked(count as usize)?;
            self.commit(before, control & WAIT_ALL);
            // A branch or DEPBAR first honors explicit waits, then
            // drains the rest. This order determines shadow reuse.
            if control & FLUSH != 0 {
                self.commit(before, WAIT_ALL);
            }
            self.issue(control, issue, operands)?;
            last = issue;
            words = tail;
        }
        self.commit(END, WAIT_ALL);
        Some(self.edits)
    }
}

// Each record gives the pre-comment and issue offsets, control bits and
// register occurrence count. Negative keys are complemented source IDs.
// On success each operand cell holds its issue row or -1 for no rename.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_scoreboard(
    data: *mut i32,
    words: i32,
    output: *mut Edit,
    capacity: i32,
) -> i32 {
    if words < 4 || capacity < 1 || data.is_null() || output.is_null() {
        return -1;
    }
    // SAFETY: the caller supplies two disjoint, aligned, pinned spans.
    let stream = unsafe { slice::from_raw_parts_mut(data, words as usize) };
    let Some(rows) = Scoreboard::default().plan(stream) else {
        return -1;
    };
    if rows.len() > capacity as usize {
        return -1;
    }
    unsafe {
        output.copy_from_nonoverlapping(rows.as_ptr(), rows.len());
    }
    rows.len() as i32
}

const VERTEX: i32 = 1;
const TESS_CONTROL: i32 = 2;
const GEOMETRY: i32 = 4;
const FRAGMENT: i32 = 5;
const OUTPUT: i32 = 3;
const PER_PATCH: i32 = 4;
const POSITION: i32 = 23;
const CLIP_DISTANCE: i32 = 5;
const USER: i32 = 38;
const VIEWPORT_MASK: i32 = 42;
const FRAGMENT_COLOR: i32 = 10;
const ONE: i32 = 0x3f80_0000;
const INVOCATION: i32 = i32::MIN;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Store {
    pub(crate) storage: i32,
    pub(crate) variable: i32,
    pub(crate) count: i32,
    pub(crate) indices: [i32; 3],
    pub(crate) value: i32,
}

pub(crate) fn stores(
    stage: i32,
    flags: i32,
    mut components: u128,
    passthrough: u32,
    patch: &mut [i32],
    fixed: &[i32],
    mut emit: impl FnMut(Store),
) {
    let mut output = |storage, variable, indices: &[i32], value| {
        let mut row = Store {
            storage,
            variable,
            count: indices.len() as i32,
            indices: [0; 3],
            value,
        };
        row.indices[..indices.len()].copy_from_slice(indices);
        emit(row);
    };
    match stage {
        0 => return,
        FRAGMENT => {
            if flags & 1 != 0 {
                for c in 0..4 {
                    output(OUTPUT, FRAGMENT_COLOR, &[1, c], 0);
                }
            }
            return;
        }
        VERTEX => {
            for c in 0..4 {
                output(OUTPUT, POSITION, &[c], if c == 3 { ONE } else { 0 });
            }
            if flags & 2 != 0 {
                for i in 0..8 {
                    output(OUTPUT, CLIP_DISTANCE, &[i], 0);
                }
            }
        }
        GEOMETRY if flags & 4 != 0 => output(OUTPUT, VIEWPORT_MASK, &[0], -1),
        _ => {}
    }
    let mut component = |location: i32, c: i32, storage: i32| {
        let indexed = flags & 8 != 0;
        let invocation = stage == TESS_CONTROL && storage == OUTPUT;
        let value = if c == 3 { ONE } else { 0 };
        let index = location.wrapping_mul(4).wrapping_add(c);
        match (indexed, invocation) {
            (true, true) => output(storage, USER, &[INVOCATION, index], value),
            (true, false) => output(storage, USER, &[index], value),
            (false, true) => output(storage, USER, &[location, INVOCATION, c], value),
            (false, false) => output(storage, USER, &[location, c], value),
        }
    };
    while components != 0 {
        let index = components.trailing_zeros() as i32;
        components &= components - 1;
        if passthrough & (1 << (index / 4)) == 0 {
            component(index / 4, index % 4, OUTPUT);
        }
    }
    patch.sort_unstable();
    for &location in patch.iter() {
        for c in 0..4 {
            component(location, c, PER_PATCH);
        }
    }
    for &location in fixed {
        if location < 0 {
            break;
        }
        for c in 0..4 {
            component(location, c, OUTPUT);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_initial_outputs(
    stage: i32,
    flags: i32,
    low: u64,
    high: u64,
    passthrough: u32,
    slots: *mut i32,
    patch: i32,
    fixed: i32,
    output: *mut Store,
    capacity: i32,
) -> i32 {
    if !(0..=FRAGMENT).contains(&stage)
        || !(0..=15).contains(&flags)
        || patch < 0
        || !(0..=15).contains(&fixed)
        || capacity < 0
        || slots.is_null()
        || output.is_null()
    {
        return -1;
    }
    // SAFETY: the caller supplies pinned, disjoint slots and result spans.
    let input = unsafe { slice::from_raw_parts_mut(slots, patch as usize + fixed as usize) };
    let (patch, fixed) = input.split_at_mut(patch as usize);
    let mut count = 0usize;
    stores(
        stage,
        flags,
        (u128::from(high) << 64) | u128::from(low),
        passthrough,
        patch,
        fixed,
        |row| {
            if count < capacity as usize {
                unsafe {
                    output.add(count).write(row);
                }
            }
            count += 1;
        },
    );
    if count > capacity as usize {
        -1
    } else {
        count as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_waits_precede_depbar_and_preserve_distinct_operand_identities() {
        for seed in 0..512 {
            let mut words = vec![];
            let mask = seed & WAIT_ALL;
            let mut expected = vec![];
            for barrier in 0..BARRIERS as i32 {
                let reg = (seed << 8) | barrier;
                // One destination appears twice and reads its own prior value.
                // A second register is an input only and must stay unchanged.
                words.extend([
                    barrier,
                    barrier,
                    (barrier << 6) | GUARDED,
                    4,
                    !reg,
                    reg,
                    reg,
                    !(reg + 8),
                ]);
            }
            words.extend([7, 8, FLUSH | mask, 0]);
            for waiting in [true, false] {
                for barrier in 0..BARRIERS as i32 {
                    if (mask & (1 << barrier) != 0) == waiting {
                        expected.push(barrier);
                    }
                }
            }
            let mut rows = [Edit::default(); 12];
            let count = unsafe {
                feo_ryu_scoreboard(
                    words.as_mut_ptr(),
                    words.len() as i32,
                    rows.as_mut_ptr(),
                    12,
                )
            };
            assert_eq!(count, 12);
            for (i, record) in words.as_chunks::<8>().0.iter().enumerate() {
                let id = i as i32;
                assert_eq!(record[4..], [id, id, id, -1]);
                assert_eq!((rows[i].value, rows[i].guard), (id * 2, id * 2 + 1));
                assert_eq!((rows[6 + i].at, rows[6 + i].issue), (7, expected[i]));
            }
        }
    }

    #[test]
    fn unguarded_overwrite_cancels_older_commits_and_reuses_the_last_guard_slot() {
        for key in 1..=256 {
            let mut stream = [
                0,
                0,
                GUARDED,
                1,
                key,
                1,
                1,
                GUARDED | (1 << 6),
                1,
                key,
                2,
                2,
                2 << 6,
                1,
                key,
                3,
                3,
                3 << 6,
                1,
                key + 1,
            ];
            let rows = Scoreboard::default().plan(&mut stream).unwrap();
            assert_eq!(rows.len(), 6);
            assert_eq!((rows[2].value, rows[3].value), (4, 3));
            assert_eq!((rows[4].issue, rows[5].issue), (2, 3));
            assert_eq!((rows[4].at, rows[5].at), (END, END));
        }
    }

    #[test]
    fn store_order_and_defaults_follow_the_stage_and_component_masks() {
        for seed in 0..512u32 {
            let bits = u128::from(seed.wrapping_mul(0x9e37_79b9))
                .wrapping_mul(0x1000000010000000100000001);
            let skip = seed.rotate_left(19);
            let stage = 1 + (seed % 4) as i32;
            let indexed = seed & 8 != 0;
            let mut patch = [23, 2, 19];
            let mut rows = vec![];
            stores(
                stage,
                14 & (seed as i32),
                bits,
                skip,
                &mut patch,
                &[4, 9, -1, 10],
                |r| rows.push(r),
            );
            let mut filtered = rows.iter().filter(|r| r.variable == USER);
            for index in 0..128 {
                if bits & (1 << index) == 0 || skip & (1 << (index / 4)) != 0 {
                    continue;
                }
                let row = filtered.next().unwrap();
                assert_eq!(row.storage, OUTPUT);
                let mut expected = vec![];
                if !indexed {
                    expected.push(index / 4);
                }
                if stage == TESS_CONTROL {
                    expected.push(INVOCATION);
                }
                expected.push(if indexed { index } else { index % 4 });
                assert_eq!(row.indices[..row.count as usize], expected);
                assert_eq!(row.value, if index % 4 == 3 { ONE } else { 0 });
            }
            for (slot, location) in [2, 19, 23, 4, 9].into_iter().enumerate() {
                for c in 0..4 {
                    let row = filtered.next().unwrap();
                    assert_eq!(row.storage, if slot < 3 { PER_PATCH } else { OUTPUT });
                    let component = row.indices[row.count as usize - 1];
                    assert_eq!(component, if indexed { location * 4 + c } else { c });
                }
            }
            assert!(filtered.next().is_none());
        }
    }

    #[test]
    fn malformed_event_sizes_and_short_action_buffers_are_rejected() {
        for count in [-1, 2, i32::MAX] {
            assert!(
                Scoreboard::default()
                    .plan(&mut [0, 0, 0, count, 42])
                    .is_none()
            );
        }
        let mut row = Edit::default();
        let mut stream = [0, 1, 0, 1, 5];
        assert_eq!(
            unsafe { feo_ryu_scoreboard(stream.as_mut_ptr(), 5, &mut row, 1) },
            -1
        );
        assert_eq!(row, Edit::default());
    }
}
