// SPDX-License-Identifier: MIT
//! Shader IR classification from Ryujinx.Graphics.Shader/IntermediateRepresentation/
//! {Instruction,StorageKind,BasicBlock}.cs. Copyright (c) Ryujinx Team and Contributors.
//!
//! Precompute the entire table so each translator worker can query immutable
//! managed storage without native calls or per-operation allocations.

use super::{
    ir_lowering::{Plan, plan},
    ir_ops::lower_double,
};

const COUNT: usize = 142;
const KINDS: usize = 17;
const ATOMIC: u8 = 1;
const COMPARISON: u8 = 2;
const TEXTURE_QUERY: u8 = 4;
const IMAGE: u8 = 8;
const IMAGE_STORE: u8 = 16;
const CONTROL_FLOW: u8 = 32;

const IO: u8 = 1;
const OUTPUT: u8 = 2;
const PER_PATCH: u8 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tables {
    plans: [Plan; COUNT],
    traits: [u8; COUNT],
    single: [u8; COUNT],
    single_flags: [u8; 3],
    kinds: [u8; KINDS],
}

// Ordinals are pinned by installer/src/ryu_ir_traits.rs. Classification
// accepts a masked opcode, except control flow, which requires an exact match.
const fn traits(op: usize) -> u8 {
    match op {
        3..=12 => ATOMIC,                   // AtomicAdd through AtomicXor
        32..=41 => COMPARISON,              // CompareEqual through CompareNotEqual
        80 | 117 | 118 => TEXTURE_QUERY,    // Lod, TextureQuerySamples, TextureQuerySize
        75 => IMAGE,                        // ImageLoad
        76 | 77 => IMAGE | IMAGE_STORE,     // ImageStore, ImageAtomic
        24..=26 | 57 | 102 => CONTROL_FLOW, // Branch, BranchIfFalse/True, Discard, Return
        _ => 0,
    }
}

const TABLES: Tables = {
    let mut tables = Tables {
        plans: [plan(0); COUNT],
        traits: [0; COUNT],
        single: [0; COUNT],
        single_flags: [0; 3],
        kinds: [0; KINDS],
    };
    let mut op = 0;
    while op < COUNT {
        tables.plans[op] = plan(op);
        tables.traits[op] = traits(op);
        tables.single[op] = lower_double(op as i32) as u8;
        op += 1;
    }
    // Flagged ops keep their low 16 bits. Only exact FP64 is narrowed.
    let mut flags = 0;
    while flags < tables.single_flags.len() {
        tables.single_flags[flags] = (lower_double((flags as i32) << 16) >> 16) as u8;
        flags += 1;
    }
    tables.kinds[1] = IO; // Input
    tables.kinds[2] = IO | PER_PATCH; // InputPerPatch
    tables.kinds[3] = IO | OUTPUT; // Output
    tables.kinds[4] = IO | OUTPUT | PER_PATCH; // OutputPerPatch
    tables
};

/// Initialize the managed shader IR metadata cache.
///
/// # Safety
/// When the byte count matches, a non-null output must point to writable
/// storage for one complete table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_ir_traits(output: *mut Tables, bytes: i32) -> i32 {
    if output.is_null() || bytes != size_of::<Tables>() as i32 {
        return -1;
    }
    // SAFETY: Validated byte count and caller-provided writable storage.
    unsafe { output.write_unaligned(TABLES) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_layout_and_invalid_buffers() {
        const BYTES: usize = size_of::<Tables>();
        assert_eq!(size_of::<Plan>(), 8);
        assert_eq!(BYTES, 1440);
        let mut buf = [0xa5_u8; BYTES + 2];
        let ptr = buf[1..].as_mut_ptr().cast::<Tables>();
        let size = BYTES as i32;
        // SAFETY: Only the exact size can cause a write. The payload is
        // surrounded by guard bytes, and invalid sizes are rejected first.
        unsafe {
            assert_eq!(feo_ryu_ir_traits(std::ptr::null_mut(), size), -1);
            for n in (0..size).chain([i32::MIN, -1, size + 1, i32::MAX]) {
                assert_eq!(feo_ryu_ir_traits(ptr, n), -1);
            }
            assert!(buf.iter().all(|&b| b == 0xa5));
            assert_eq!(feo_ryu_ir_traits(ptr, size), 0);
            assert_eq!(ptr.read_unaligned(), TABLES);
        }
        assert_eq!([buf[0], buf[BYTES + 1]], [0xa5; 2]);

        // FNV-1a from pinned C# after the lowering plans: six selector bits
        // for each opcode, TurnDoubleIntoFloat on each opcode and the three
        // flag words, then all storage selector bits in enum order.
        let payload = &buf[1..=BYTES];
        let hash = payload[COUNT * size_of::<Plan>()..]
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
        assert_eq!(hash, 0x54aa_8c08_11dd_ddd5);
    }

    #[test]
    fn pinned_selectors_and_precision() {
        assert_eq!(TABLES.single_flags, [0, 1, 1]);
        assert_eq!(TABLES.kinds[..5], [0, 1, 5, 3, 7]);
        assert_eq!(TABLES.kinds[5..], [0; KINDS - 5]);
        let mut counts = [0; 6];
        for (op, flags) in TABLES.traits.into_iter().enumerate() {
            for (bit, count) in counts.iter_mut().enumerate() {
                *count += (flags >> bit) & 1;
            }
            if flags & IMAGE_STORE != 0 {
                assert_ne!(flags & IMAGE, 0);
            }
            assert_eq!(TABLES.single[op], lower_double(op as i32) as u8);
        }
        assert_eq!(counts, [10, 10, 3, 3, 2, 5]);
    }
}
