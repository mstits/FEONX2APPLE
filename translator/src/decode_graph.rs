// SPDX-License-Identifier: MIT
//! Shared graph export for the two offline instruction streams. The graph
//! carries the final usage summary, so no instruction batches cross back
//! from the managed block builder for a second pass.

use crate::{amp_decode, decode_cfg, decoder::Usage};

pub(super) struct Image<'a> {
    pub code: &'a [u8],
    pub start: u64,
    pub constants: &'a [u8],
    pub slots: &'a [u16],
}

#[derive(Default)]
pub(super) struct Scan<'a> {
    pub stage: u32,
    pub outputs: &'a [i32],
    pub usage: Usage,
}

// Both counts fit in 31 bits because the image is at most i32::MAX bytes.
// A block's logical fallthrough can differ from the presence of a CFG edge
// (notably an Ampere CALL to a function which never returns).
pub(super) fn block_flags(count: usize, next: bool, pushes: usize) -> u64 {
    (count as u64) | ((next as u64) << 32) | ((pushes as u64) << 33)
}

unsafe fn input<'a, T>(ptr: *const T, len: i32) -> Result<&'a [T], i32> {
    if len == 0 {
        return Ok(&[]);
    }
    if len < 0 || ptr.is_null() || !ptr.is_aligned() {
        return Err(-1);
    }
    // SAFETY: The caller pins nonempty inputs. Each element is at most
    // eight bytes and i32 lengths fit within isize bytes on arm64.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len as usize) })
}

/// Return the required u64 count, leaving short buffers untouched. The
/// output is the architecture's graph followed by ordered attribute lists.
///
/// # Safety
/// The caller pins the six input buffers of the specified element counts
/// and provides a disjoint writable output buffer for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_decode_graph(
    code: *const u8,
    code_len: i32,
    start: u64,
    constants: *const u8,
    constant_len: i32,
    slots: *const u16,
    slot_count: i32,
    rows: *const u32,
    row_count: i32,
    entries: *const u64,
    entry_count: i32,
    outputs: *const i32,
    output_count: i32,
    stage: u32,
    mode: i32,
    output: *mut u64,
    capacity: i32,
) -> i32 {
    if capacity < 0 || (capacity != 0 && (output.is_null() || !output.is_aligned())) {
        return -1;
    }
    let result = (|| {
        // SAFETY: All six borrowed arrays are pinned through the call.
        let (image, rows, entries, outputs) = unsafe {
            (
                Image {
                    code: input(code, code_len)?,
                    start,
                    constants: input(constants, constant_len)?,
                    slots: input(slots, slot_count)?,
                },
                input(rows, row_count)?,
                input(entries, entry_count)?,
                input(outputs, output_count)?,
            )
        };
        let mut scan = Scan {
            stage,
            outputs,
            ..Scan::default()
        };
        let mut words = match mode {
            0 if entries.is_empty() && !rows.is_empty() => {
                decode_cfg::graph(image, rows, &mut scan)?
            }
            1 | 2 if rows.is_empty() => amp_decode::graph(image, entries, mode == 2, &mut scan)?,
            _ => return Err(-1),
        };
        scan.usage.write(&mut words);
        Ok(words)
    })();
    let words = match result {
        Ok(words) => words,
        Err(error) => return error,
    };
    if words.len() <= capacity as usize {
        // SAFETY: Successful graphs are nonempty and fit the caller's
        // separate, aligned span. Nothing is retained.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), output, words.len()) };
    }
    i32::try_from(words.len()).unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null;

    #[test]
    fn indirect_branches_use_the_guard_not_the_secondary_condition() {
        let mut slots = [0u16; 16384];
        slots[0xe250 >> 2] = 1;
        slots[0xe300 >> 2] = 2;
        let rows = [0u32, 15 | 1 << 22, 31 | 1 << 22]; // BRX and EXIT
        let amp_slots = [0u16; 4096];
        for guard in 0..16u64 {
            for condition in 0..16u64 {
                let maxwell = [
                    0,
                    0xe250_0000_0000_0700 | guard << 16 | condition,
                    0xe300_0000_0007_000f,
                ];
                let ampere = [
                    if condition & 1 == 0 { 0x949 } else { 0x958 } | guard << 12,
                    condition << 23,
                    0x794d,
                    7 << 23,
                ];
                for (mode, code, table, metadata) in [
                    (0, &maxwell[..], &slots[..], &rows[..]),
                    (1, &ampere[..], &amp_slots[..], &[][..]),
                ] {
                    let mut out = [0; 64];
                    // SAFETY: Both images and the disjoint output span live
                    // through the call. All empty spans have count zero.
                    let len = unsafe {
                        feo_ryu_decode_graph(
                            code.as_ptr().cast(),
                            size_of_val(code) as i32,
                            0,
                            null(),
                            0,
                            table.as_ptr(),
                            table.len() as i32,
                            metadata.as_ptr(),
                            metadata.len() as i32,
                            null(),
                            0,
                            null(),
                            0,
                            0,
                            mode,
                            out.as_mut_ptr(),
                            out.len() as i32,
                        )
                    };
                    assert!(len > 0 && len <= 64);
                    let has_next = guard != 7;
                    let count = 1 + usize::from(has_next);
                    assert_eq!(out[5], count as u64);
                    assert_eq!(out[9 + count], 1 | (u64::from(has_next) << 32));
                }
            }
        }
    }

    #[test]
    fn rejects_malformed_cross_architecture_inputs_before_writing() {
        let code = [0x794du64, 7 << 23];
        let slots = [0u16; 4096];
        let mut out = [u64::MAX; 32];
        for (mode, slot_count, row_count, entry_count, outputs) in [
            (-1, 4096, 0, 0, 0),
            (3, 4096, 0, 0, 0),
            (1, 4095, 0, 0, 0),
            (1, 4096, 1, 0, 0),
            (1, 4096, 0, 1, 0),
            (1, 4096, 0, -1, 0),
            (1, 4096, 0, 0, 1),
            (1, 4096, 0, 0, -1),
        ] {
            // SAFETY: The bad lengths and null inputs are rejected before
            // slicing. All valid spans are live test allocations.
            let status = unsafe {
                feo_ryu_decode_graph(
                    code.as_ptr().cast(),
                    16,
                    0,
                    null(),
                    0,
                    slots.as_ptr(),
                    slot_count,
                    null(),
                    row_count,
                    null(),
                    entry_count,
                    null(),
                    outputs,
                    0,
                    mode,
                    out.as_mut_ptr(),
                    32,
                )
            };
            assert_eq!(status, -1);
            assert_eq!(out, [u64::MAX; 32]);
        }
    }

    #[test]
    fn only_the_final_ampere_graph_contributes_attributes() {
        let pt = 7u128 << 12 | 7 << 87;
        for n in 1..=256 {
            let attr = (n % 128) * 4 + 0x80;
            let mut code = vec![
                pt | 0x944 | (32 << 32), // CALL to EXIT-only tail
                pt | 0x526,              // discarded input indexing
                pt | 0x94d,
            ];
            code.extend(std::iter::repeat_n(
                pt | 0x321 | 255 << 24 | (attr << 40),
                n as usize,
            ));
            code.push(pt | 0x94d);
            let slots = [0; 4096];
            let mut out = [0; 64];
            // SAFETY: Nonempty arrays are disjoint and live for this call.
            let len = unsafe {
                feo_ryu_decode_graph(
                    code.as_ptr().cast(),
                    size_of_val(code.as_slice()) as i32,
                    0,
                    null(),
                    0,
                    slots.as_ptr(),
                    4096,
                    null(),
                    0,
                    null(),
                    0,
                    null(),
                    0,
                    1,
                    1,
                    out.as_mut_ptr(),
                    out.len() as i32,
                )
            };
            assert!(len > 0 && len <= 64);
            assert_eq!(out[1], 1);
            assert_eq!(
                &out[len as usize - 6..len as usize],
                &[0, 1, (n % 128) as u64, 0, 0, 0]
            );
        }
    }
}
