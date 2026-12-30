// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Metal attachment formats shared by live pipelines and serialized prewarm keys.

const D16: u32 = 250;
const D32: u32 = 252;
const S8: u32 = 253;
const D32S8: u32 = 260;
const X32S8: u32 = 261;

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pso_ds_pair(depth: *mut u32, stencil: *mut u32) {
    if depth.is_null() || stencil.is_null() {
        return;
    }
    // The key owns both fields. Fill a missing plane of combined storage,
    // leaving any conflicting formats intact for validation.
    unsafe {
        match (depth.read_unaligned(), stencil.read_unaligned()) {
            (0, D32S8) => depth.write_unaligned(D32S8),
            (D32S8, 0) => stencil.write_unaligned(D32S8),
            _ => {}
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn pso_ds_valid(depth: u32, stencil: u32) -> i32 {
    i32::from(matches!(
        (depth, stencil),
        (D32S8, D32S8) | (0 | D16 | D32, 0 | S8 | X32S8)
    ))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn pso_color_valid(format: u32) -> i32 {
    // Zero marks an unused attachment. Only admit renderable Metal formats.
    i32::from(matches!(
        format,
        0 | 10..=14 | 20 | 22..=25 | 30..=34 | 40..=43 | 53..=55
            | 60 | 62..=65 | 70..=74 | 80..=81 | 90..=94 | 103..=105
            | 110 | 112..=115 | 123..=125
    ))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn pso_color_int_kind(format: u32) -> i32 {
    match format {
        13 | 23 | 33 | 53 | 63 | 73 | 91 | 103 | 113 | 123 => 1, // unsigned
        14 | 24 | 34 | 54 | 64 | 74 | 104 | 114 | 124 => 2,      // signed
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pso_formats_valid(
    colors: *const u32,
    depth: u32,
    stencil: u32,
) -> i32 {
    if pso_ds_valid(depth, stencil) == 0 || colors.is_null() {
        return 0;
    }
    // Every pipeline key has eight color slots, including unused ones.
    for i in 0..8 {
        if pso_color_valid(unsafe { colors.add(i).read_unaligned() }) == 0 {
            return 0;
        }
    }
    1
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn nvn_depth16_clear_value(depth: f64) -> f64 {
    if !(depth > 0.0 && depth < 1.0) {
        return depth;
    }
    // Apple GPUs truncate load clears but round fragment depths. A quarter
    // step inside the rounded bin survives conversion to float in Metal.
    let max = f64::from(u16::MAX);
    let rounded = (depth * max).round();
    if rounded >= max {
        1.0
    } else {
        (rounded + 0.25) / max
    }
}
