//! NVN2 control records referenced by the offline shader helpers. Read a
//! fixed prefix for scalar fields. The variable-length feedback table uses
//! the same decoder as a full translation job.
use crate::job_plan;
use serde_json::Value;
use std::{
    ffi::{CString, c_char},
    panic::catch_unwind,
    ptr, slice,
};

const PREFIX: usize = 0x6c;
const MAGIC: u32 = 0x9876_1234;
const VERSION: u32 = 0xc9;

// Fixed-width fields keep the bridge independent of Rust enum and Option
// layout. A valid empty c1 slice must retain the input buffer's Python type,
// while an invalid range yields an empty bytes object.
#[repr(C)]
#[derive(Default, Debug)]
pub struct Control {
    nvn2: u32,
    instructions: u32,
    code: u32,
    c1_start: u32,
    c1_valid: u32,
    local: u32,
    early: u32,
}

fn control(data: &[u8], code_len: usize) -> Control {
    let word = |offset| {
        data.get(offset..)
            .and_then(|b| b.first_chunk::<4>())
            .map_or(0, |bytes| u32::from_le_bytes(*bytes))
    };
    let code = word(0x44);
    let c1_start = word(0x40);
    Control {
        nvn2: u32::from(data.len() >= 0x48 && word(0) == MAGIC && word(4) == VERSION),
        instructions: word(0x38),
        code,
        c1_start,
        c1_valid: u32::from(data.len() >= 0x48 && c1_start <= code && code as usize <= code_len),
        local: word(0x68),
        early: u32::from(data.get(0x5b).is_some_and(|&v| v != 0)),
    }
}

/// Read a control prefix without crossing the bridge with the code area.
///
/// # Safety
/// The caller keeps the input readable for len bytes during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_ampere(
    data: *const u8,
    len: usize,
    code_len: usize,
) -> Control {
    if data.is_null() || len > isize::MAX as usize {
        return Control::default();
    }
    // SAFETY: the prefix is within the immutable, caller-owned range.
    let prefix = unsafe { slice::from_raw_parts(data, len.min(PREFIX)) };
    control(prefix, code_len)
}

/// Return a JSON layout, null for no table, or a diagnostic string. A null
/// pointer signals a bridge failure.
///
/// # Safety
/// The caller keeps the control readable for len bytes during this call.
/// Release each non-null result exactly once with feo_shader_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_ampere_feedback(data: *const u8, len: usize) -> *mut c_char {
    if data.is_null() || len > isize::MAX as usize {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: the input remains pinned until this function returns.
        let ctl = unsafe { slice::from_raw_parts(data, len) };
        let result =
            job_plan::ampere_feedback(ctl).unwrap_or_else(|error| Value::String(error.to_string()));
        CString::new(serde_json::to_vec(&result).ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn minimum_lengths_are_field_specific() {
        let mut ctl = [0xff; PREFIX];
        ctl[..4].copy_from_slice(&MAGIC.to_le_bytes());
        ctl[4..8].copy_from_slice(&VERSION.to_le_bytes());
        for n in 0..=ctl.len() {
            let header = control(&ctl[..n], 0);
            assert_eq!(header.nvn2 != 0, n >= 0x48);
            assert_eq!(header.early != 0, n > 0x5b);
            assert_eq!(header.local != 0, n >= 0x6c);
            assert_eq!(header.instructions != 0, n >= 0x3c);
            assert_eq!(header.code != 0, n >= 0x48);
            assert_eq!(header.c1_valid, 0);
        }
    }

    #[test]
    fn prefix_ffi_accepts_unaligned_control_and_checks_size() {
        let mut record = [0_u8; PREFIX + 5];
        record[1..5].copy_from_slice(&MAGIC.to_le_bytes());
        record[5..9].copy_from_slice(&VERSION.to_le_bytes());
        let ctl = &record[1..];
        // SAFETY: the complete valid slice is live for the call. The null
        // and oversized arguments must be rejected before any dereference.
        unsafe {
            assert_eq!(feo_shader_ampere(ctl.as_ptr(), ctl.len(), 0).nvn2, 1);
            assert_eq!(feo_shader_ampere(ptr::null(), PREFIX, 0).nvn2, 0);
            assert_eq!(feo_shader_ampere(ctl.as_ptr(), usize::MAX, 0).nvn2, 0);
        }
    }

    #[test]
    fn constants_must_fit_the_supplied_code_area() {
        let mut ctl = [0; 0x48];
        for (start, end, valid) in [(0u32, 16u32, 1), (16, 16, 1), (4, 3, 0), (0, 17, 0)] {
            ctl[0x40..0x44].copy_from_slice(&start.to_le_bytes());
            ctl[0x44..].copy_from_slice(&end.to_le_bytes());
            let header = control(&ctl, 16);
            assert_eq!(
                (header.c1_start, header.code, header.c1_valid),
                (start, end, valid)
            );
        }
    }

    #[test]
    fn feedback_bridge_preserves_absent_and_invalid_tables() {
        let mut ctl = [0_u8; 0xcc];
        // SAFETY: null and oversized inputs are rejected before dereference.
        // Each valid call borrows ctl only until it returns, and we inspect
        // and release both allocations independently.
        unsafe {
            assert!(feo_shader_ampere_feedback(ptr::null(), 0).is_null());
            assert!(feo_shader_ampere_feedback(ctl.as_ptr(), usize::MAX).is_null());
            let absent = feo_shader_ampere_feedback(ctl.as_ptr(), ctl.len());
            ctl[0xc4] = 1;
            ctl[0xc8] = 2;
            let invalid = feo_shader_ampere_feedback(ctl.as_ptr(), ctl.len());
            assert!(!absent.is_null() && !invalid.is_null());
            assert_eq!(CStr::from_ptr(absent).to_bytes(), b"null");
            assert_eq!(
                CStr::from_ptr(invalid).to_bytes(),
                br#""transform feedback table extends outside its control section""#
            );
            crate::feo_shader_free(absent);
            crate::feo_shader_free(invalid);
        }
    }
}
