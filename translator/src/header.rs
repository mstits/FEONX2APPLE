// SPDX-License-Identifier: MIT
//! Ryujinx graphics shader program headers (SPH), as extended by nxnative.
//! Adapted from Ryujinx.Graphics.Shader/Translation/ShaderHeader.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.
//! The native translator and the Mac shader builder use the same field decoder.

pub(crate) const SIZE: usize = 0x50;
const FRAGMENT: u32 = 5;
const ATTRIBUTES: usize = 32;
pub(crate) const SCALARS: usize = 23;
pub(crate) const OUTPUTS: usize = SCALARS + ATTRIBUTES * 2;
const MAX_OUTPUTS: usize = 240;
pub(crate) const CAPACITY: usize = OUTPUTS + MAX_OUTPUTS;

// An SPH stores one of 256 possible interpolation rows in each byte.
// Keep the first used component next to its coordinates. A branch on each
// component would dominate the cost of parsing fragment headers.
const IMAP: [[i32; 2]; 256] = {
    let mut rows = [[0; 2]; 256];
    let mut mask = 0;
    while mask < rows.len() {
        let mut lane = 0;
        while lane < 4 {
            let v = (mask >> (2 * lane)) as i32 & 3;
            rows[mask][0] |= v << (8 * lane);
            if rows[mask][1] == 0 {
                rows[mask][1] = v;
            }
            lane += 1;
        }
        mask += 1;
    }
    rows
};

pub(crate) struct ShaderHeader<'a>(pub(crate) &'a [u8; SIZE]);

impl ShaderHeader<'_> {
    fn word(&self, n: usize) -> u32 {
        let i = 4 * n;
        u32::from_le_bytes([self.0[i], self.0[i + 1], self.0[i + 2], self.0[i + 3]])
    }

    fn stage(&self) -> u32 {
        // Type zero in a graphics header denotes the first vertex program.
        ((self.word(0) >> 10) & 15).max(1)
    }

    pub(crate) fn kills_pixels(&self) -> bool {
        self.word(0) & (1 << 15) != 0
    }

    pub(crate) fn local_sizes(&self) -> [u32; 3] {
        [1, 2, 3].map(|i| self.word(i) & 0xff_ffff)
    }

    pub(crate) fn omap_targets(&self) -> u32 {
        self.word(18)
    }

    pub(crate) fn omap_depth(&self) -> bool {
        self.word(19) & 2 != 0
    }

    pub(crate) fn interpolation(&self) -> impl Iterator<Item = &'static [i32; 2]> + '_ {
        self.0[0x18..0x18 + ATTRIBUTES]
            .iter()
            .map(|&v| &IMAP[v as usize])
    }

    // Scalar order matches the managed properties. Each row stores
    // X, Y, Z and W in byte order and the first used interpolation in
    // its second word. The target ABI is little-endian Apple silicon.
    pub(crate) fn decode(&self, fields: &mut [i32; CAPACITY]) -> usize {
        let a = self.word(0);
        let b = self.word(1);
        let c = self.word(2);
        let d = self.word(3);
        let e = self.word(4);
        let [low, high, crs] = self.local_sizes();
        let scalars: [u32; SCALARS] = [
            a & 31,
            a >> 5 & 31,
            self.stage(),
            a >> 14 & 1,
            self.kills_pixels() as u32,
            a >> 16 & 1,
            a >> 17 & 15,
            a >> 24 & 1,
            a >> 26 & 1,
            a >> 27 & 1,
            a >> 28,
            low,
            b >> 24,
            high,
            c >> 24,
            crs,
            d >> 24 & 15,
            e & 4095,
            e >> 12 & 255,
            e >> 24,
            self.omap_targets(),
            self.word(19) & 1,
            self.omap_depth() as u32,
        ];
        fields[..SCALARS].copy_from_slice(&scalars.map(|x| x as i32));
        for (at, components) in fields[SCALARS..OUTPUTS]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(self.interpolation())
        {
            at.copy_from_slice(components);
        }
        let mut count = 0;
        if self.stage() != FRAGMENT {
            // Non-fragment output bits enumerate byte offsets into a
            // 240-word attribute record, in increasing attribute order.
            for (byte, &mask) in self.0[0x32..].iter().enumerate() {
                let mut bits = mask;
                while bits != 0 {
                    let word = 8 * byte + bits.trailing_zeros() as usize;
                    fields[OUTPUTS + count] = (4 * word) as i32;
                    count += 1;
                    bits &= bits - 1;
                }
            }
        }
        count
    }
}

/// Decode a complete 80-byte SPH. Return the number of non-fragment
/// output words, or -1 without writing on a short input or output.
///
/// # Safety
/// The input must remain readable for SIZE bytes. The output must have
/// room for CAPACITY aligned i32s, disjoint from the input. No pointer
/// is retained. This leaf call cannot block or enter the managed runtime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_shader_header(
    src: *const u8,
    len: i32,
    dest: *mut i32,
    capacity: i32,
) -> i32 {
    if len < SIZE as i32 || capacity < CAPACITY as i32 || src.is_null() || dest.is_null() {
        return -1;
    }
    // SAFETY: The managed span exposes at least SIZE contiguous bytes.
    let header = ShaderHeader(unsafe { &*src.cast::<[u8; SIZE]>() });
    let mut fields = [0; CAPACITY];
    let count = header.decode(&mut fields);
    // SAFETY: The caller pins a separate stack span. The output count is
    // bounded by the 240 bits in the 30-byte output map.
    unsafe { dest.copy_from_nonoverlapping(fields.as_ptr(), OUTPUTS + count) };
    count as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8], dest: &mut [i32]) -> i32 {
        // SAFETY: Both pointers come from disjoint live slices. The ABI
        // verifies their advertised lengths before accessing either one.
        unsafe {
            feo_ryu_shader_header(
                bytes.as_ptr(),
                bytes.len() as i32,
                dest.as_mut_ptr(),
                dest.len() as i32,
            )
        }
    }

    #[test]
    fn reject_truncation_before_writing() {
        let bytes = [0; SIZE];
        let mut out = [-7; CAPACITY];
        for end in 0..SIZE {
            assert_eq!(read(&bytes[..end], &mut out), -1);
        }
        for end in 0..CAPACITY {
            assert_eq!(read(&bytes, &mut out[..end]), -1);
        }
        assert_eq!(out, [-7; CAPACITY]);
    }

    #[test]
    fn all_header_fields_and_output_order() {
        let mut out = [0; CAPACITY];
        assert_eq!(read(&[255; SIZE], &mut out), 240);
        assert_eq!(
            &out[..SCALARS],
            &[
                31, 31, 15, 1, 1, 1, 15, 1, 1, 1, 15, 0xffffff, 255, 0xffffff, 255, 0xffffff, 15,
                4095, 255, 255, -1, 1, 1
            ]
        );
        assert!(
            out[SCALARS..OUTPUTS]
                .as_chunks::<2>()
                .0
                .iter()
                .all(|row| *row == [0x03030303, 3])
        );
        for (i, &word) in out[OUTPUTS..].iter().enumerate() {
            assert_eq!(word as usize, i * 4);
        }
        // Exhaustive single-bit test for the non-fragment output map.
        for bit in 0..MAX_OUTPUTS {
            let mut bytes = [0; SIZE];
            bytes[0x32 + bit / 8] = 1 << (bit % 8);
            out.fill(-1);
            assert_eq!(read(&bytes, &mut out), 1);
            assert_eq!(out[2], 1);
            assert_eq!(out[OUTPUTS] as usize, bit * 4);
            assert_eq!(out[OUTPUTS + 1], -1);
        }
    }

    #[test]
    fn fragment_header_exposes_every_interpolation_combination() {
        for seed in 0..=255u8 {
            let mut bytes = [0; SIZE];
            bytes[1] = (FRAGMENT << 2) as u8;
            for i in 0..ATTRIBUTES {
                bytes[0x18 + i] = seed.wrapping_add(i as u8);
            }
            bytes[72..76].copy_from_slice(&0x8000_014fu32.to_le_bytes());
            bytes[76] = 2;
            let mut out = [-1; CAPACITY];
            assert_eq!(read(&bytes, &mut out), 0);
            assert_eq!(out[2], 5);
            assert_eq!(out[20] as u32, 0x8000_014f);
            assert_eq!(out[21..23], [0, 1]);
            assert_eq!(out[OUTPUTS], -1);
            for (i, row) in out[SCALARS..OUTPUTS].as_chunks::<2>().0.iter().enumerate() {
                let mask = seed.wrapping_add(i as u8);
                let mut first = 0;
                for c in (0..4).rev() {
                    let value = i32::from(mask >> (c * 2) & 3);
                    assert_eq!(i32::from(row[0].to_le_bytes()[c]), value);
                    if value != 0 {
                        first = value;
                    }
                }
                assert_eq!(row[1], first);
            }
        }
    }
}
