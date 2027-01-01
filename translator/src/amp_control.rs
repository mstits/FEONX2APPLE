// SPDX-License-Identifier: MIT
//! Ampere operand routing, control transfers and compute descriptor layouts.
//! Adapted from nxnative's InstEmitAmpere.cs (Ryujinx Team and Contributors,
//! and seedds, MIT).

const BRA: u64 = 0x947;
const BRX: u64 = 0x949;
const BRXU: u64 = 0x958;
const EXIT: u64 = 0x94d;
const KILL: u64 = 0x95b;
const CALL: u64 = 0x944;

// The ALU reader owns the low three header bits. Source selection occupies
// the remaining bits without shifting any temporary IDs or growing the plan.
const UNIFORM: i32 = 1;
const SOURCES: i32 = 2;
const REG: i32 = 0;
const UREG: i32 = 1;
const IMM: i32 = 2;
const CBUF: i32 = 3;
const BINDLESS: i32 = 4;
const INVALID: i32 = 7;

fn source_fields(lo: u64, hi: u64, uniform: bool) -> i32 {
    let form = (lo >> 9) & 7;
    let slot = (lo >> 32) as i32;
    let (kind, value, bank) = match form {
        1 if uniform => (UREG, slot & 63, 0),
        1 => (REG, slot & 255, 0),
        // The whole 32-bit immediate is still available in the original op.
        2 | 4 => (IMM, 0, 0),
        3 | 5 if !uniform => {
            if hi & (1 << 27) != 0 {
                (BINDLESS, 0, slot & 63)
            } else {
                (CBUF, 0, (slot >> 22) & 31)
            }
        }
        6 | 7 if !uniform => (UREG, slot & 63, 0),
        _ => return INVALID << 3,
    };
    let swap = i32::from(matches!(form, 2 | 3 | 7));
    let a = (hi as i32 >> 8) & 3;
    let middle = if kind == IMM {
        0
    } else {
        (slot >> 31 & 1) | (slot >> 29 & 2)
    };
    let c = (hi as i32 >> 11 & 1) | (hi as i32 >> 9 & 2);
    kind << 3 | swap << 6 | a << 7 | middle << 9 | c << 11 | bank << 13 | value << 19
}

/// Apply only to EmitAmpereAlu plans. MOV and HMNMX2 defer their operand
/// reads until the logical-move and half-precision checks have completed.
pub(crate) fn attach_sources(lo: u64, hi: u64, words: &mut [i32]) {
    if let Some(flags) = words.first_mut()
        && (*flags & SOURCES != 0 || matches!(lo & 511, 0x002 | 0x040))
    {
        *flags |= source_fields(lo, hi, *flags & UNIFORM != 0);
    }
}

// Predicate True, without inversion, means no test at all. Inverted PT
// remains an explicit bitwise-not so the IR retains the original identity.
fn predicate(raw: u64, uniform: bool) -> i32 {
    let bits = (raw & 15) as i32;
    if bits == 7 {
        -1
    } else {
        bits | (i32::from(uniform) << 4)
    }
}

fn displacement(lo: u64, hi: u64) -> i64 {
    // Sign extend the 48-bit word displacement at bits 34..82. Transfers
    // are relative to the next 16-byte instruction.
    let words = (lo >> 34) | (hi << 30);
    ((words << 16) as i64 >> 14) + 16
}

pub(crate) fn plan(_row: u32, lo: u64, hi: u64, words: &mut Vec<i32>) {
    let opcode = lo & 4095;
    match opcode {
        BRA | CALL => {
            let delta = displacement(lo, hi);
            words.extend([delta as i32, (delta >> 32) as i32]);
            if opcode == BRA {
                // BRA has a regular guard and a possibly uniform condition.
                // A branch to the next instruction has no observable effect.
                if delta == 16 {
                    return;
                }
                for test in [
                    predicate(lo >> 12, false),
                    predicate(hi >> 23, hi & (1 << 27) != 0),
                ] {
                    if test >= 0 {
                        words.push(test);
                    }
                }
            }
        }
        BRX | BRXU => {
            let reg = (lo >> 24) as u8;
            words.extend([
                displacement(lo, hi) as i32,
                i32::from(reg),
                i32::from(opcode == BRXU),
            ]);
        }
        // EXIT and KILL are already inside the outer instruction guard.
        EXIT | KILL => words.extend([predicate(hi >> 23, false), i32::from(opcode == KILL)]),
        _ => {}
    }
}

// Each row is [source start, exclusive end, destination bank, byte bias].
// Negative bank tags ask the managed reader to report a diagnostic or bind
// a live acceleration structure. Push blocks and descriptor arrays are
// laid out once per shader, independent of the number of c[0] reads.
const UNIFORM_ERROR: i32 = -1;
const ACCEL_ERROR: i32 = -2;
const ACCEL: i32 = -3;
const MAX_ROWS: usize = 17;

pub(crate) fn ranges(layout: &[i32]) -> Vec<i32> {
    let mut rows = Vec::with_capacity(4 * MAX_ROWS);
    if layout.len() < 5 {
        return rows;
    }
    let count = |i: usize| layout.get(i).copied().unwrap_or(0);
    let mut add = |start: i32, end: i32, bank: i32, base: i32| {
        if start < end {
            rows.extend([start, end, bank, base.wrapping_sub(start)]);
        }
    };
    let mut pos = 16i32;
    for block in 0..8 {
        let bytes = count(if block == 0 { 4 } else { 6 + block }).wrapping_add(15) & !15;
        let end = pos.wrapping_add(bytes);
        add(pos, end, 24, (block as i32) * 256);
        pos = end;
    }
    let storage = pos.wrapping_add(layout[0].wrapping_mul(16));
    let limit = pos.saturating_add(256).min(storage);
    add(pos, limit, 0, 0x210);
    add(limit, storage, UNIFORM_ERROR, limit.wrapping_sub(pos));
    pos = storage;
    for (index, stride, bank, base) in [
        (1, 16, 0, 0x310),
        (2, 8, 2, 0x20),
        (5, 8, 2, 0x168),
        (6, 8, 2, 0x568),
    ] {
        let end = pos.wrapping_add(count(index).wrapping_mul(stride));
        add(pos, end, bank, base);
        pos = end;
    }
    let size = layout[3];
    let accel = layout
        .get(14)
        .map_or(size, |images| pos.wrapping_add(images.wrapping_mul(8)));
    add(pos, accel, 2, 0x120);
    let limit = accel.saturating_add(256).min(size);
    add(accel, limit, ACCEL, 0);
    add(limit, size, ACCEL_ERROR, limit.wrapping_sub(accel));
    rows
}

/// Prepare all NVN2 compute descriptor intervals for one translator context.
/// Returns a word count or -1 on invalid input or insufficient capacity.
///
/// # Safety
/// Pin disjoint, aligned i32 spans of the given lengths, with initialized
/// input and exclusively writable output, for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_amp_layout(
    layout: *const i32,
    len: i32,
    output: *mut i32,
    capacity: i32,
) -> i32 {
    if layout.is_null() || output.is_null() || len < 0 || capacity < 0 {
        return -1;
    }
    // SAFETY: managed code pins the immutable layout for this call.
    let input = unsafe { std::slice::from_raw_parts(layout, len as usize) };
    let rows = ranges(input);
    if rows.len() > capacity as usize {
        return -1;
    }
    // SAFETY: the owned result fits and cannot overlap the provided span.
    unsafe { std::ptr::copy_nonoverlapping(rows.as_ptr(), output, rows.len()) };
    rows.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        *state
    }
    fn add(hash: &mut u64, values: &[i32]) {
        for &v in values {
            *hash = (*hash ^ u64::from(v as u32)).wrapping_mul(1_099_511_628_211);
        }
    }

    // Check the same ASrc tuples and invalid-form diagnostics as the pinned
    // C# AAluSrcs implementation. This includes immediate modifier suppression,
    // the three reversed forms, both uniform reg widths and push bank remaps.
    #[test]
    fn pinned_8192_source_triples() {
        let mut hash = 0;
        let mut state = 91;
        for t in 0..8192 {
            let uniform = t & 8 != 0;
            let lo =
                (next(&mut state) & !4095) | ((t & 7) << 9) | if uniform { 0x090 } else { 0x020 };
            let hi = next(&mut state);
            let flags = SOURCES | i32::from(uniform);
            let mut words = [flags, -2, 0, -8, 1];
            attach_sources(lo, hi, &mut words);
            let f = words[0];
            assert_eq!(f & 7, flags);
            assert_eq!(words[1..], [-2, 0, -8, 1]);
            let kind = f >> 3 & 7;
            if kind == INVALID {
                add(&mut hash, &[-1]);
                continue;
            }
            let (reg, mask) = if uniform { (UREG, 63) } else { (REG, 255) };
            let source = |k, value, bank, shift: u32| {
                [
                    k,
                    value,
                    bank,
                    i32::from(t & 16 != 0 && f >> shift & 1 != 0),
                    i32::from(t & 32 != 0 && f >> shift & 2 != 0),
                ]
            };
            let a = source(reg, (lo >> 24) as i32 & mask, 0, 7);
            let c = source(reg, hi as i32 & mask, 0, 11);
            let mut bank = f >> 13 & 63;
            let mut value = match kind {
                IMM => (lo >> 32) as i32,
                CBUF | BINDLESS => (lo >> 38) as i32 & 65535,
                _ => f >> 19 & 255,
            };
            if kind == CBUF && bank > 24 {
                if value >= 256 {
                    add(&mut hash, &[-2]);
                    continue;
                }
                value += (bank - 24) * 256;
                bank = 24;
            }
            let b = source(kind, value, bank, 9);
            for operand in if f & 64 != 0 { [a, c, b] } else { [a, b, c] } {
                add(&mut hash, &operand);
            }
        }
        assert_eq!(hash, 2_603_566_707_458_488_964);
    }

    fn layout_call(layout: &[i32], out: &mut [i32]) -> i32 {
        // SAFETY: these borrowed spans are pinned and disjoint.
        unsafe {
            feo_ryu_amp_layout(
                layout.as_ptr(),
                layout.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        }
    }

    // Reference fingerprint from AMapC0, including partial legacy layouts
    // and acceleration structures, with both out-of-bounds diagnostics.
    #[test]
    fn pinned_512_compute_layouts() {
        let mut state = 37;
        let mut hash = 0;
        for t in 0..512 {
            let layout: Vec<_> = (0..t % 16)
                .map(|i| {
                    let max = match i {
                        3 => 3500,
                        4 | 7..=13 => 256,
                        _ => 30,
                    };
                    ((next(&mut state) >> 32) % max) as i32
                })
                .collect();
            let mut output = [-99; 4 * MAX_ROWS + 1];
            let n = layout_call(&layout, &mut output);
            assert!(n >= 0 && n % 4 == 0);
            assert_eq!(output[n as usize], -99);
            let rows = output[..n as usize].as_chunks::<4>().0;
            for offset in (-1..3600).step_by(7) {
                let row = rows.iter().find(|r| r[0] <= offset && offset < r[1]);
                let &[_, _, bank, bias] = row.unwrap_or(&[0; 4]);
                match bank {
                    UNIFORM_ERROR | ACCEL_ERROR => add(&mut hash, &[bank]),
                    ACCEL => add(&mut hash, &[0, 0x900 + offset + bias]),
                    _ => add(&mut hash, &[bank, offset + bias]),
                }
            }
        }
        assert_eq!(hash, 13_879_368_520_434_007_127);
    }

    #[test]
    fn branch_conditions_and_signed_targets() {
        let mut words = Vec::new();
        for guard in 0..16 {
            for cond in 0..32 {
                let hi = cond << 23;
                let flags = guard << 12;
                words.clear();
                plan(0, BRA | flags, hi, &mut words);
                assert_eq!(words, [16, 0]); // fallthrough drops both predicates
                words.clear();
                plan(0, BRA | flags | (1 << 34), hi, &mut words);
                let mut expected = vec![20, 0];
                if guard != 7 {
                    expected.push(guard as i32);
                }
                if cond & 15 != 7 {
                    expected.push(cond as i32);
                }
                assert_eq!(words, expected);
                for opcode in [EXIT, KILL] {
                    words.clear();
                    plan(0, opcode | flags, hi, &mut words);
                    let p = if cond & 15 == 7 {
                        -1
                    } else {
                        (cond & 15) as i32
                    };
                    assert_eq!(words, [p, i32::from(opcode == KILL)]);
                }
            }
        }
        for d in [-(1i64 << 47), -7, -1, 0, 1, 1i64 << 30, (1i64 << 47) - 1] {
            let next = 16 + d * 4;
            let reg = 0xff << 24;
            for op in [BRA, CALL, BRX, BRXU] {
                words.clear();
                let lo = (d as u64) << 34 | reg | op;
                plan(0, lo, (d as u64) >> 30, &mut words);
                if matches!(op, BRX | BRXU) {
                    assert_eq!(words, [next as i32, 255, i32::from(op == BRXU)]);
                } else {
                    assert_eq!(&words[..2], &[next as i32, (next >> 32) as i32]);
                }
            }
        }
    }

    #[test]
    fn delayed_reads_and_atomic_layout_writes() {
        let mut marker = vec![12];
        plan(0, 0x950, 0, &mut marker);
        assert_eq!(marker, [12]);
        for op in [0x002, 0x040] {
            let mut words = [0, -51, 0];
            attach_sources(op | 4 << 9, 0, &mut words);
            assert_eq!(words, [IMM << 3, -51, 0]);
        }
        let mut output = [123; 4 * MAX_ROWS];
        let layout = [17, 1, 1, 4096, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1];
        assert_eq!(layout_call(&layout, &mut output[..4 * MAX_ROWS - 1]), -1);
        assert_eq!(output, [123; 4 * MAX_ROWS]);
        assert_eq!(layout_call(&layout, &mut output), 4 * MAX_ROWS as i32);
    }
}
