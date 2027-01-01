// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Resolve NVN descriptor words against the submitting queue and propagate
//! argument generations across all resource stages on a queue restore.
use core::sync::atomic::{AtomicU64, Ordering};

const STAGES: usize = 7;
const TEXTURE_MASK: u64 = (1 << 20) - 1;
const C2_TEXTURE: u32 = 0x20;
const C2_SEPARATE: u32 = 0x168;
const C2_SAMPLER: u32 = 0x568;
const C2_END: u32 = C2_SAMPLER + 128 * 8;

#[repr(C)]
struct Tables {
    textures: *const [u64; 256],
    samplers: *const [u64; 128],
    images: *const [u64; 32],
    texture_base: *const i32,
    sampler_base: *const i32,
}

// The hardware word is 32 bits. Texture IDs occupy the low 20 bits and
// saturate after rebasing. Host sampler IDs can extend above bit 31.
#[unsafe(no_mangle)]
extern "C" fn feo_m3_bound(raw: u64, texture_base: i32, sampler_base: i32) -> u64 {
    let word = u64::from(raw as u32);
    let texture = word & TEXTURE_MASK;
    let sampler = word >> 20;
    let t = if texture == 0 {
        0
    } else {
        texture
            .wrapping_add_signed(i64::from(texture_base))
            .min(TEXTURE_MASK)
    };
    let s = if sampler == 0 {
        0
    } else {
        sampler.wrapping_add_signed(i64::from(sampler_base))
    };
    t | (s << 20)
}

impl Tables {
    // S itself never moves. The caller holds the submission lock while
    // a restored queue replaces its contents, including both pool bases.
    #[inline]
    unsafe fn resolve(&self, word: u64) -> u64 {
        unsafe { feo_m3_bound(word, *self.texture_base, *self.sampler_base) }
    }

    #[inline]
    unsafe fn combined(&self, stage: usize, slot: u32) -> u64 {
        unsafe {
            // Combined slots 32..39 overlap the image words of driver c2.
            if (32..40).contains(&slot) {
                let image = (*self.images.add(stage))[slot as usize - 32];
                if image != 0 {
                    return image;
                }
            }
            (*self.textures.add(stage))[slot as usize]
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_texture(t: &Tables, stage: i32, slot: u32) -> u64 {
    if stage as usize >= STAGES || slot >= 256 {
        return 0;
    }
    unsafe { t.resolve(t.combined(stage as usize, slot)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_image_slot(t: &Tables, stage: i32, slot: u32) -> u64 {
    if stage as usize >= STAGES || slot >= 32 {
        return 0;
    }
    unsafe { t.resolve((*t.images.add(stage as usize))[slot as usize]) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_c2(t: &Tables, stage: i32, offset: u32) -> u64 {
    let stage = stage as usize;
    if stage >= STAGES || offset & 7 != 0 || !(C2_TEXTURE..C2_END).contains(&offset) {
        return 0;
    }
    unsafe {
        let word = if offset < C2_SEPARATE {
            t.combined(stage, (offset - C2_TEXTURE) / 8)
        } else if offset < C2_SAMPLER {
            (*t.textures.add(stage))[128 + ((offset - C2_SEPARATE) / 8) as usize]
        } else {
            (*t.samplers.add(stage))[((offset - C2_SAMPLER) / 8) as usize]
        };
        t.resolve(word)
    }
}

// A nonzero combined handle can address slot zero only if the active
// texture pool actually registered one. A missing registration is unbound.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_zero_slot(base: i32, serials: *const AtomicU64) -> i32 {
    if (base as u32) <= TEXTURE_MASK as u32
        && unsafe { (*serials.add(base as usize)).load(Ordering::Acquire) } != 0
    {
        base
    } else {
        -1
    }
}

// Compute seven distinct generations once and copy them in consecutive
// lanes to each column. The two push generations follow in sequence.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_dirty_all(
    seq: &mut u64,
    columns: &[*mut [u64; STAGES]; 10],
    push: &mut [u64; 2],
) {
    let start = *seq;
    let stages = core::array::from_fn(|i| start.wrapping_add(i as u64 + 1));
    for &column in columns {
        unsafe { column.write(stages) };
    }
    *push = [start.wrapping_add(8), start.wrapping_add(9)];
    *seq = push[1];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_wraps_each_stage_and_push_independently() {
        let mut state = [[0_u64; STAGES]; 10];
        let columns = state.each_mut().map(core::ptr::from_mut);
        for i in 0..256 {
            let mut seq = u64::MAX - i;
            let mut push = [0; 2];
            unsafe { feo_m3_dirty_all(&mut seq, &columns, &mut push) };
            for column in &state {
                for (stage, &value) in column.iter().enumerate() {
                    assert_eq!(value, (stage as u64).wrapping_sub(i));
                }
            }
            assert_eq!(push, [7_u64.wrapping_sub(i), 8_u64.wrapping_sub(i)]);
            assert_eq!(seq, push[1]);
        }
    }

    #[test]
    fn only_registered_pool_zero_resolves() {
        let serials = core::array::from_fn::<_, 256, _>(|i| AtomicU64::new((i % 3) as u64));
        for i in 0..256 {
            let got = unsafe { feo_m3_zero_slot(i, serials.as_ptr()) };
            assert_eq!(got, if i % 3 == 0 { -1 } else { i });
        }
        for i in [-1, i32::MIN, 1 << 20, i32::MAX] {
            assert_eq!(unsafe { feo_m3_zero_slot(i, core::ptr::null()) }, -1);
        }
    }
}
