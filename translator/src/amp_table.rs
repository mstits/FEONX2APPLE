// SPDX-License-Identifier: MIT
//! Ampere instruction lookup adapted from InstEmitAmpere*.cs (Ryujinx
//! Team and Contributors, seedds). The compile-time table supplies both
//! operand classification and shared instruction emitter selectors.

use crate::decode_table::{BRA, Name, TEX};
use crate::dispatch_roots::{AMPERE, CALLBACKS, MAXWELL};

const SLOTS: usize = 4096;
pub(super) const GUARD: u16 = 1 << 8;
pub(super) const BANK: u16 = 1 << 9;
pub(super) const GPR: u16 = 1 << 10;
pub(super) const UR: u16 = 1 << 11;

// Values below 512 match all eight operand forms. Remaining values are
// exact instructions which take precedence, regardless of order.
const FORMS: [(usize, Name, u16, u16); 192] = [
    (0x947, Name::Bra, BRA, 0),
    (0x949, Name::Brx, BRA, 0),
    (0x958, Name::Brx, BRA, 0),
    (0x94d, Name::Exit, BRA, 0),
    (0x95b, Name::Kil, BRA, 0),
    (0x950, Name::Ret, BRA, 0),
    (0x944, Name::Cal, BRA, 0),
    (0x348, Name::Nop, 0, 0),
    (0x918, Name::Nop, 0, 0),
    (0x91a, Name::Nop, 0, 0),
    (0x945, Name::Nop, 0, 0),
    (0x941, Name::Nop, 0, 0),
    (0x942, Name::Nop, 0, 0),
    (0x946, Name::Nop, 0, 0),
    (0x948, Name::Nop, 0, 0),
    (0x9ab, Name::Nop, 0, 0),
    (0x355, Name::Nop, 0, 0),
    (0x356, Name::Nop, 0, 0),
    (0xf55, Name::Nop, 0, 0),
    (0xf56, Name::Nop, 0, 0),
    (0x021, Name::Fadd, 0, GPR),
    (0x020, Name::Fmul, 0, GPR),
    (0x023, Name::Ffma, 0, GPR),
    (0x029, Name::Dadd, 0, GPR),
    (0x028, Name::Dmul, 0, GPR),
    (0x02b, Name::Dfma, 0, GPR),
    (0x02a, Name::Dsetp, 0, 0),
    (0x009, Name::Fmnmx, 0, GPR),
    (0x00a, Name::Fset, 0, GPR),
    (0x00b, Name::Fsetp, 0, 0),
    (0x008, Name::Sel, 0, GPR),
    (0x108, Name::Mufu, 0, GPR),
    (0x105, Name::F2i, 0, GPR),
    (0x106, Name::I2f, 0, GPR),
    (0x111, Name::F2i, 0, GPR),
    (0x112, Name::I2f, 0, GPR),
    (0x045, Name::I2f, 0, GPR),
    (0x107, Name::F2f, 0, GPR),
    (0x113, Name::F2f, 0, GPR),
    (0x104, Name::F2f, 0, GPR),
    (0x110, Name::F2f, 0, GPR),
    (0x03e, Name::F2f, 0, GPR),
    (0x043, Name::F2i, 0, GPR),
    (0x030, Name::Hadd2, 0, GPR),
    (0x032, Name::Hmul2, 0, GPR),
    (0x031, Name::Hfma2, 0, GPR),
    (0x035, Name::Hfma2, 0, GPR),
    (0x002, Name::Mov, 0, GPR),
    (0x007, Name::Sel, 0, GPR),
    (0x087, Name::Sel, 0, GUARD | UR),
    (0x00c, Name::Isetp, 0, 0),
    (0x08c, Name::Isetp, 0, GUARD),
    (0x010, Name::Iadd3, 0, GPR),
    (0x090, Name::Iadd3, 0, GUARD | UR),
    (0x024, Name::Imad, 0, GPR),
    (0x0a4, Name::Imad, 0, GUARD | UR),
    (0x025, Name::Imad, 0, GPR),
    (0x027, Name::Imad, 0, GPR),
    (0x026, Name::Idp, 0, GPR),
    (0x0a5, Name::Imad, 0, GUARD | UR),
    (0x012, Name::Lop3, 0, GPR),
    (0x092, Name::Lop3, 0, GUARD | UR),
    (0x019, Name::Shf, 0, GPR),
    (0x099, Name::Shf, 0, GUARD | UR),
    (0x011, Name::Lea, 0, GPR),
    (0x091, Name::Lea, 0, GUARD | UR),
    (0x017, Name::Imnmx, 0, GPR),
    (0x085, Name::Imnmx, 0, GUARD | UR),
    (0x013, Name::I2i, 0, GPR),
    (0x038, Name::I2i, 0, GPR),
    (0x016, Name::Prmt, 0, GPR),
    (0x096, Name::Prmt, 0, GUARD | UR),
    (0x109, Name::Popc, 0, GPR),
    (0x0bf, Name::Popc, 0, GUARD | UR),
    (0x100, Name::Flo, 0, GPR),
    (0x0bd, Name::Flo, 0, GUARD | UR),
    (0x101, Name::Flo, 0, GPR),
    (0x0be, Name::Flo, 0, GUARD | UR),
    (0x01a, Name::Bfe, 0, GPR),
    (0x09a, Name::Bfe, 0, GUARD | UR),
    (0x01b, Name::Bfe, 0, GPR),
    (0x29b, Name::Bfe, 0, GUARD | UR),
    (0x89b, Name::Bfe, 0, GUARD | UR),
    (0x014, Name::Vabsdiff, 0, GPR),
    (0x882, Name::Mov, 0, GUARD | UR),
    (0x883, Name::P2r, 0, GUARD | UR),
    (0xc82, Name::Mov, 0, GUARD | UR),
    (0x805, Name::Cs2r, 0, GPR),
    (0x919, Name::S2r, 0, GPR),
    (0x925, Name::Pixld, 0, GPR),
    (0x9c3, Name::S2r, 0, GUARD | UR),
    (0x3c2, Name::Mov, 0, UR),
    (0xab9, Name::Ldc, 0, GUARD | UR),
    (0xabb, Name::Ldc, 0, GUARD | UR),
    (0xb82, Name::Ldc, 0, GPR),
    (0x582, Name::Ldc, 0, GPR),
    (0x822, Name::Fswzadd, 0, GPR),
    (0x804, Name::R2p, 0, 0),
    (0x204, Name::R2p, 0, 0),
    (0x803, Name::P2r, 0, GPR),
    (0x203, Name::P2r, 0, GPR),
    (0x81c, Name::Psetp, 0, 0),
    (0x89c, Name::Psetp, 0, GUARD),
    (0x21f, Name::Psetp, 0, 0),
    (0x80d, Name::Isetp, 0, 0),
    (0x806, Name::Vote, 0, GPR),
    (0x886, Name::Vote, 0, UR),
    (0x389, Name::Shfl, 0, GPR),
    (0x589, Name::Shfl, 0, GPR),
    (0x989, Name::Shfl, 0, GPR),
    (0xf89, Name::Shfl, 0, GPR),
    (0x326, Name::Ipa, 0, GPR),
    (0x526, Name::Ipa, 0, GPR),
    (0x3ad, Name::Ipa, 0, GPR),
    (0x321, Name::Ald, 0, GPR),
    (0x322, Name::Ast, 0, 0),
    (0x920, Name::Al2p, 0, GPR),
    (0x981, Name::Ldg, 0, GPR),
    (0x381, Name::Ldg, 0, GPR),
    (0x8b8, Name::Ldg, 0, GUARD | UR),
    (0xf8c, Name::Atoms, 0, GPR),
    (0x986, Name::Stg, 0, 0),
    (0x386, Name::Stg, 0, 0),
    (0x98e, Name::Red, 0, 0),
    (0x9a8, Name::Atom, 0, GPR),
    (0x3a8, Name::Atom, 0, GPR),
    (0x3a9, Name::Atom, 0, GPR),
    (0x983, Name::Ldl, 0, GPR),
    (0x984, Name::Lds, 0, GPR),
    (0x387, Name::Stl, 0, 0),
    (0x987, Name::Stl, 0, 0),
    (0x388, Name::Sts, 0, 0),
    (0x988, Name::Sts, 0, 0),
    (0x38c, Name::Atoms, 0, GPR),
    (0x38d, Name::Atoms, 0, GPR),
    (0x992, Name::Membar, 0, 0),
    (0x9ab, Name::Membar, 0, 0),
    (0xb60, Name::Tex, TEX, GPR),
    (0x361, Name::Tex, TEX, GPR),
    (0x364, Name::Tld4, TEX, GPR),
    (0x367, Name::Tld, TEX, GPR),
    (0xf60, Name::Tex, TEX, GPR),
    (0xf63, Name::Tld4, TEX, GPR),
    (0xf66, Name::Tld, TEX, GPR),
    (0xf6c, Name::Txd, TEX, GPR),
    (0xf69, Name::Tmml, TEX, GPR),
    (0x36a, Name::Tmml, TEX, GPR),
    (0xb66, Name::Tld, TEX, GPR),
    (0xb63, Name::Tld4, TEX, GPR),
    (0xb69, Name::Tmml, TEX, GPR),
    (0xb6c, Name::Txd, TEX, GPR),
    (0x36d, Name::Txd, TEX, GPR),
    (0xb6f, Name::Txq, TEX, GPR),
    (0x370, Name::Txq, TEX, GPR),
    (0xf6f, Name::Txq, TEX, GPR),
    (0xb97, Name::Suld, 0, GPR),
    (0xf97, Name::Suld, 0, GPR),
    (0xb99, Name::Suld, 0, GPR),
    (0xb9b, Name::Sust, 0, 0),
    (0xf9b, Name::Sust, 0, 0),
    (0xb9d, Name::Sust, 0, 0),
    (0x593, Name::Suatom, 0, GPR),
    (0x595, Name::Suatom, 0, GPR),
    (0x59f, Name::Sured, 0, 0),
    (0x998, Name::Suld, 0, GPR),
    (0x99a, Name::Suld, 0, GPR),
    (0x99c, Name::Sust, 0, 0),
    (0x99e, Name::Sust, 0, 0),
    (0x394, Name::Suatom, 0, GPR),
    (0x396, Name::Suatom, 0, GPR),
    (0x3a0, Name::Sured, 0, 0),
    (0xb1d, Name::Bar, 0, 0),
    (0x23c, Name::Hfma2, 0, GPR),
    (0x237, Name::Imad, 0, GPR),
    (0x83b, Name::Lds, 0, GPR),
    (0x23a, Name::Mov, 0, GPR),
    (0x3a1, Name::Vote, 0, GPR),
    (0x3c4, Name::Vote, 0, UR),
    (0x034, Name::Hsetp2, 0, 0),
    (0x033, Name::Hset2, 0, GPR),
    (0x040, Name::Hadd2, 0, GPR),
    (0x124, Name::Out, 0, GPR),
    (0x923, Name::Isberd, 0, GPR),
    (0x927, Name::Ast, 0, 0),
    (0x34e, Name::Lepc, 0, GPR),
    (0x357, Name::Nop, 0, 0),
    (0x957, Name::Nop, 0, 0),
    (0x3d0, Name::Nop, 0, 0),
    (0x9d4, Name::Nop, 0, 0),
    (0x3d1, Name::Nop, 0, 0),
    (0x3d3, Name::Nop, 0, 0),
    (0x3d2, Name::Nop, 0, GPR),
];

pub(super) struct Dispatch {
    pub slots: [u16; SLOTS],
    pub metadata: [u32; AMPERE.len()],
}

impl Dispatch {
    const fn build() -> Self {
        let mut table = Self {
            // An unknown instruction can write to either register file.
            slots: [GPR | UR; SLOTS],
            metadata: [0; AMPERE.len()],
        };
        table.metadata[0] = (AMPERE[0] as u32) << 24;
        let mut pass = 0;
        while pass < 2 {
            let family = pass == 0;
            let mut i = 0;
            while i < FORMS.len() {
                let (mut op, name, props, flags) = FORMS[i];
                let row = i + 1;
                i = row;
                if family != (op < 512) {
                    continue;
                }
                assert!(op < SLOTS && flags & 255 == 0);
                table.metadata[row] =
                    name as u32 | ((props as u32) << 8) | ((AMPERE[row] as u32) << 24);
                while op < SLOTS {
                    let mut bits = flags | row as u16;
                    if family && flags & GUARD == 0 && matches!(op >> 9, 3 | 5) {
                        bits |= BANK;
                    }
                    table.slots[op] = bits;
                    op += if family { 512 } else { SLOTS };
                }
            }
            pass += 1;
        }
        // Direct LDC and ULDC ignore the ALU operand form.
        table.slots[0xb82] |= BANK;
        table.slots[0xab9] |= BANK;
        table.slots[0xabb] |= BANK;
        table
    }
}

pub(super) static DISPATCH: Dispatch = Dispatch::build();

/// Copy the immutable dispatch data for clients of the table ABI.
///
/// # Safety
/// Each output must be a separate writable pinned buffer of the indicated
/// element count for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_amp_table(
    index: *mut u16,
    slots: i32,
    metadata: *mut u32,
    rows: i32,
    maxwell: *mut u8,
    selectors: i32,
    callbacks: i32,
) -> i32 {
    if index.is_null()
        || !index.is_aligned()
        || slots != SLOTS as i32
        || metadata.is_null()
        || !metadata.is_aligned()
        || rows != AMPERE.len() as i32
        || maxwell.is_null()
        || selectors != MAXWELL.len() as i32
        || callbacks != CALLBACKS.len() as i32
    {
        return -1;
    }
    // SAFETY: the three aligned output slices have the exact sizes of
    // their immutable, non-overlapping sources.
    unsafe {
        index.copy_from_nonoverlapping(DISPATCH.slots.as_ptr(), SLOTS);
        metadata.copy_from_nonoverlapping(DISPATCH.metadata.as_ptr(), AMPERE.len());
        maxwell.copy_from_nonoverlapping(MAXWELL.as_ptr(), MAXWELL.len());
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_forms_prefer_last_exact_registration_then_last_family() {
        for (op, &actual) in DISPATCH.slots.iter().enumerate() {
            let find = |key| FORMS.iter().rposition(|row| row.0 == key);
            let id = find(op).or_else(|| find(op & 511));
            let Some(i) = id else {
                assert_eq!(actual, GPR | UR);
                continue;
            };
            let (key, name, props, flags) = FORMS[i];
            let bank = matches!(op, 0xb82 | 0xab9 | 0xabb)
                || key < 512 && flags & GUARD == 0 && matches!(op >> 9, 3 | 5);
            assert_eq!(actual as u8 as usize, i + 1);
            assert_eq!(actual & !255, flags | if bank { BANK } else { 0 });
            let meta = DISPATCH.metadata[i + 1];
            assert_eq!(meta as u8, name as u8);
            assert_eq!((meta >> 8) as u16, props);
            assert_eq!((meta >> 24) as u8, AMPERE[i + 1]);
        }
        assert_eq!(
            CALLBACKS[AMPERE[(DISPATCH.slots[0x9ab] & 255) as usize] as usize].0,
            "AErrbar"
        );
    }

    #[test]
    fn invalid_layout_rejects_the_whole_batch_before_writing() {
        let mut slots = [u16::MAX; SLOTS];
        let mut meta = [u32::MAX; AMPERE.len()];
        let mut max = [u8::MAX; MAXWELL.len()];
        let good = [
            SLOTS as i32,
            AMPERE.len() as i32,
            MAXWELL.len() as i32,
            CALLBACKS.len() as i32,
        ];
        for i in 0..=4 {
            let mut sizes = good;
            if i < 4 {
                sizes[i] -= 1;
            }
            // SAFETY: these distinct arrays are writable at all requested sizes.
            let result = unsafe {
                feo_ryu_amp_table(
                    slots.as_mut_ptr(),
                    sizes[0],
                    meta.as_mut_ptr(),
                    sizes[1],
                    max.as_mut_ptr(),
                    sizes[2],
                    sizes[3],
                )
            };
            if i < 4 {
                assert_eq!(result, -1);
                assert_eq!(slots, [u16::MAX; SLOTS]);
                assert_eq!(meta, [u32::MAX; AMPERE.len()]);
                assert_eq!(max, [u8::MAX; MAXWELL.len()]);
            } else {
                assert_eq!(result, 0);
                assert_eq!(slots, DISPATCH.slots);
                assert_eq!(meta, DISPATCH.metadata);
                assert_eq!(max, MAXWELL);
            }
        }
    }
}
