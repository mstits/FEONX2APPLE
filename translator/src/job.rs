// SPDX-License-Identifier: MIT
//! Resource queries for dmsh_xlate. Adapted from nxnative Program.cs
//! (Copyright (c) 2026 nxnative contributors) and Ryujinx TextureHandle.cs
//! (Copyright (c) Ryujinx Team and Contributors, MIT).
use std::slice;

const TEXTURE_BASE: i32 = 0x20;
const IMAGE_BASE: i32 = 0x120;
const SEPARATE_BASE: i32 = 0x168;
const SAMPLER_BASE: i32 = 0x568;
pub(crate) const SEPARATE_SLOT: usize = 128;
const SLOTS: usize = 256;
const IMAGE_SLOT: usize = ((IMAGE_BASE - TEXTURE_BASE) / 8) as usize;
const IMAGE_COUNT: usize = 8;
pub(crate) const IMAGE_END: usize = IMAGE_SLOT + IMAGE_COUNT;

// TextureHandle packs two 14-bit word offsets and a four-bit kind. Combined
// handles (0) and constant sampler handles (3) have only one texture word.
// In a split pair either word can be the texture. Ray tracing relocates the
// same byte tables from c[2] to the descriptor segment of c[3].
pub(crate) fn slot(handle: i32, bank: i32, image: bool, rt: Option<i32>) -> Option<usize> {
    let expected = if rt.is_some() { 3 } else { 2 };
    if bank >= 0 && bank & 0xffff != expected {
        return None;
    }
    let offset = rt.map_or(0, |base| base.wrapping_add(0x430));
    let lookup = |word: i32| {
        let b = ((word & 0x3fff) * 4).wrapping_sub(offset);
        if b % 8 != 0 {
            return None;
        }
        if image {
            (IMAGE_BASE..IMAGE_BASE + 8 * IMAGE_COUNT as i32)
                .contains(&b)
                .then(|| ((b - IMAGE_BASE) / 8) as usize)
        } else if (TEXTURE_BASE..SEPARATE_BASE).contains(&b) {
            Some(((b - TEXTURE_BASE) / 8) as usize)
        } else if (SEPARATE_BASE..SAMPLER_BASE).contains(&b) {
            Some(SEPARATE_SLOT + ((b - SEPARATE_BASE) / 8) as usize)
        } else {
            None
        }
    };
    lookup(handle).or_else(|| match handle as u32 >> 28 {
        0 | 3 => None,
        _ => lookup(handle >> 14),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn feo_ryu_slot(handle: i32, bank: i32, image: i32, rt: i32, offset: i32) -> i32 {
    slot(handle, bank, image != 0, (rt != 0).then_some(offset)).map_or(-1, |s| s as i32)
}

// Shared by the translator and the planner comparison harness.
// On input, value is a packed handle except for an explicit metadata query.
// On output, value is always a slot. Guesses never request metadata.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Query {
    pub(crate) kind: i32,
    pub(crate) value: i32,
    pub(crate) bank: i32,
    pub(crate) ty: i32,
    pub(crate) length: i32,
    pub(crate) accurate: i32,
}

pub(crate) const IMAGE: i32 = 0;
pub(crate) const TEXTURE: i32 = 1;
pub(crate) const METADATA: i32 = 2;
pub(crate) const GUESS: i32 = 3;

// SamplerType flags. Shadowing does not affect dimensions. Only textures
// distinguish multisampling here.
pub(crate) const MASK: i32 = 0xff;
pub(crate) const ARRAY: i32 = 1 << 8;
pub(crate) const MULTISAMPLE: i32 = 1 << 9;
pub(crate) const TEXTURE_2D: i32 = 3;

#[derive(Clone, Copy)]
enum Shape {
    Unknown,
    Known(i32),
    Mixed,
}

impl Shape {
    fn observe(&mut self, ty: i32) {
        match *self {
            Self::Unknown => *self = Self::Known(ty),
            Self::Known(prev) if prev != ty => *self = Self::Mixed,
            _ => {}
        }
    }
}

pub(crate) fn resolve(rows: &mut [Query], rt: Option<i32>, guessed_image: bool) -> Option<usize> {
    let mut images = [Shape::Unknown; IMAGE_COUNT];
    let mut textures = [Shape::Unknown; SLOTS];
    let mut guessed = [false; SLOTS];
    let mut queried = [false; SLOTS];
    for q in rows.iter() {
        match q.kind {
            IMAGE if q.length == 1 => {
                if let Some(i) = slot(q.value, q.bank, true, rt) {
                    images[i].observe(q.ty & (MASK | ARRAY));
                }
            }
            TEXTURE if q.length == 1 && q.accurate != 0 => {
                if let Some(i) = slot(q.value, q.bank, false, rt) {
                    textures[i].observe(q.ty & (MASK | ARRAY | MULTISAMPLE));
                }
            }
            IMAGE | TEXTURE => {}
            METADATA => *queried.get_mut(q.value as usize)? = true,
            GUESS => {
                if let Some(i) = slot(q.value, -1, false, rt) {
                    guessed[i] = true;
                }
            }
            _ => return None,
        }
    }
    if guessed_image && rt.is_some() {
        guessed[IMAGE_SLOT..IMAGE_END].fill(true);
    }

    // Each result consumes at least one input query or guessed handle, or
    // one distinct RT image observation. Reuse the caller's storage.
    let mut count = 0;
    for i in 0..SLOTS {
        if !queried[i] && !guessed[i] {
            continue;
        }
        let (kind, index, shape) = if (IMAGE_SLOT..IMAGE_END).contains(&i) {
            let image = i - IMAGE_SLOT;
            (IMAGE, image, images[image])
        } else {
            (TEXTURE, i, textures[i])
        };
        let (kind, index, ty) = match shape {
            // A regular 2D texture already used the correct first-pass default.
            Shape::Known(TEXTURE_2D) if kind == TEXTURE => continue,
            Shape::Known(ty) => (kind, index, ty),
            _ if queried[i] => (METADATA, i, 0),
            _ => continue,
        };
        *rows.get_mut(count)? = Query {
            kind,
            value: index as i32,
            ty,
            ..Query::default()
        };
        count += 1;
    }
    Some(count)
}

/// # Safety
/// The caller pins `count` initialized, exclusively borrowed Query records
/// until this function returns. No pointer survives the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_resolve_queries(
    data: *mut Query,
    count: i32,
    rt: i32,
    offset: i32,
    guessed_image: i32,
) -> i32 {
    if count == 0 {
        return 0;
    }
    if data.is_null() || !data.is_aligned() || count < 0 {
        return -1;
    }
    // SAFETY: the managed span contains count contiguous records. The byte
    // length of any nonnegative i32 count fits isize on the arm64 target.
    let rows = unsafe { slice::from_raw_parts_mut(data, count as usize) };
    resolve(rows, (rt != 0).then_some(offset), guessed_image != 0).map_or(-1, |used| used as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: i32, value: i32, ty: i32) -> Query {
        Query {
            kind,
            value,
            ty,
            ..Query::default()
        }
    }

    #[test]
    fn handle_layout_and_bank_selection() {
        for k in 0..512 {
            let rt = k % 2 == 1;
            let offset = k * 4;
            let base = if rt { offset + 0x430 } else { 0 };
            let bank = if rt { 3 } else { 2 };
            let kind = (k / 2) % 16;
            let low = (0x568 + base) / 4;
            for (b, tex, img) in [
                (0x18, -1, -1),
                (0x20, 0, -1),
                (0x24, -1, -1),
                (0x118, 31, -1),
                (0x120, 32, 0),
                (0x158, 39, 7),
                (0x160, 40, -1),
                (0x168, 128, -1),
                (0x560, 255, -1),
                (0x568, -1, -1),
            ] {
                let high = (b + base) / 4;
                let packed = low | (high << 14) | (kind << 28);
                for (image, expected) in [(0, tex), (1, img)] {
                    let check = |h, c| feo_ryu_slot(h, c, image, i32::from(rt), offset);
                    assert_eq!(check(high, bank | (k << 16)), expected);
                    assert_eq!(check(high, bank + 1), -1);
                    assert_eq!(
                        check(packed, -1),
                        if matches!(kind, 0 | 3) { -1 } else { expected }
                    );
                }
            }
        }
    }

    #[test]
    fn query_resolution_preserves_default_and_rejects_mixed_shapes() {
        for k in 0..512 {
            let index = 128 + k % 128;
            let handle = 90 + (index - 128) * 2;
            let ty = (1 + k % 5) | ((k % 4) << 8);
            let observed = Query {
                bank: 2,
                length: 1,
                accurate: 1,
                ..row(TEXTURE, handle, ty)
            };
            let mut rows = [
                observed,
                Query {
                    ty: ty | 1024,
                    ..observed
                },
                Query {
                    ty: 0,
                    accurate: 0,
                    ..observed
                },
                Query {
                    ty: 0,
                    length: 2,
                    ..observed
                },
                Query {
                    ty: 0,
                    bank: 3,
                    ..observed
                },
                row(GUESS, handle, 0),
                row(METADATA, index, 0),
            ];
            let mut batch = rows;
            let expected = usize::from(ty != TEXTURE_2D);
            assert_eq!(resolve(&mut batch, None, false), Some(expected));
            if expected > 0 {
                assert_eq!(batch[0], row(TEXTURE, index, ty));
            }
            rows[1].ty = ty ^ MULTISAMPLE;
            let mut mixed = rows;
            assert_eq!(resolve(&mut mixed, None, false), Some(1));
            assert_eq!(mixed[0], row(METADATA, index, 0));
            assert_eq!(resolve(&mut rows[..6], None, false), Some(0));
        }
    }

    #[test]
    fn ray_queries_recover_all_unambiguous_images() {
        for k in 0..256 {
            let offset = k * 8;
            let mut rows: [Query; IMAGE_COUNT] = std::array::from_fn(|i| Query {
                length: 1,
                bank: 3,
                ..row(IMAGE, (offset + 0x550) / 4 + 2 * i as i32, 0x703)
            });
            let mut untouched = rows;
            assert_eq!(resolve(&mut untouched, Some(offset), false), Some(0));
            // SAFETY: the array is initialized and exclusively borrowed.
            let n = unsafe {
                feo_ryu_resolve_queries(rows.as_mut_ptr(), IMAGE_COUNT as i32, 1, offset, 1)
            };
            assert_eq!(n, IMAGE_COUNT as i32);
            for (i, &r) in rows.iter().enumerate() {
                assert_eq!(r, row(IMAGE, i as i32, ARRAY | TEXTURE_2D));
            }
            let islot = k % 8;
            let im = Query {
                length: 1,
                bank: 2,
                ..row(IMAGE, 72 + islot * 2, 3)
            };
            let mut mixed = [im, Query { ty: 4, ..im }, row(METADATA, 32 + islot, 0)];
            assert_eq!(resolve(&mut mixed, None, false), Some(1));
            assert_eq!(mixed[0], row(METADATA, 32 + islot, 0));
        }
    }

    #[test]
    fn bad_records_leave_the_batch_unchanged() {
        for k in 0..256 {
            let mut batch = [row(METADATA, 1, 0), row(METADATA, 256 + k, 0)];
            let before = batch;
            assert_eq!(resolve(&mut batch, None, false), None);
            assert_eq!(batch, before);
        }
    }
}
