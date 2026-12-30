// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors

// MTLSamplerBorderColor order matters when more than one twin would work.
const BORDERS: [[f32; 4]; 3] = [[0.0; 4], [0.0, 0.0, 0.0, 1.0], [1.0; 4]];

// The caller supplies four RGBA floats and three wrap modes. Only a return
// value of one initializes the second sampler index and four shader weights.
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_border(
    color: *const f32,
    wrap: *const u8,
    reduction: i32,
    nearest: *mut i32,
    twin: *mut i32,
    weights: *mut f32,
) -> i32 {
    if color.is_null() || nearest.is_null() {
        return 0;
    }
    let color = unsafe { color.cast::<[f32; 4]>().read_unaligned() };
    let index = if color[3] > 0.5 {
        1 + usize::from(color[0] > 0.5)
    } else {
        0
    };
    unsafe { nearest.write_unaligned(index as i32) };
    // Each Metal colour maps to itself above. The exact-match shortcut
    // distinguishes signed zeros, unlike the channel comparisons below.
    let base = BORDERS[index];
    if color.map(f32::to_bits) == base.map(f32::to_bits)
        || matches!(reduction, 1 | 2)
        || wrap.is_null()
        || twin.is_null()
        || weights.is_null()
    {
        return 0;
    }
    let wrap = unsafe { wrap.cast::<[u8; 3]>().read() };
    if !wrap.iter().any(|mode| matches!(mode, 4 | 5)) {
        return 0;
    }

    // A channel shared by both samplers cannot be corrected. Fall back to
    // transparent black and opaque white when the nearest has no valid twin.
    let (first, second) = (0..BORDERS.len())
        .find(|&other| {
            other != index
                && (0..4).all(|ch| BORDERS[other][ch] != base[ch] || color[ch] == base[ch])
        })
        .map_or((0, 2), |other| (index, other));
    let factors = core::array::from_fn(|ch| {
        let delta = BORDERS[second][ch] - BORDERS[first][ch];
        if delta == 0.0 {
            0.0
        } else {
            (color[ch] - BORDERS[first][ch]) / delta
        }
    });
    unsafe {
        nearest.write_unaligned(first as i32);
        twin.write_unaligned(second as i32);
        weights.cast::<[f32; 4]>().write_unaligned(factors);
    }
    1
}
