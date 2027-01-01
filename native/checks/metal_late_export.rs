// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
unsafe extern "C" {
    fn pinned_label(table: i32, value: usize) -> *const c_char;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_labels() {
    for value in 0..=600 {
        for (table, found) in [
            vertex_format(value),
            pixel_format(value),
            STEPS.get(value).copied(),
            TOPOLOGIES.get(value).copied(),
            FACTORS.get(value).copied(),
            OPERATIONS.get(value).copied(),
            Some(mask(value)),
        ]
        .into_iter()
        .enumerate()
        {
            let p = unsafe { pinned_label(table as i32, value) };
            let want = (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) });
            assert_eq!(found, want, "table {table} value {value}");
        }
    }
}
