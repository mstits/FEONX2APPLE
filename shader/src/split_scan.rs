//! Binary input and output for splitter passes. Python holds its byte string
//! or mapped file open during a call. Only options and small results use JSON.
use anyhow::{Result, bail};
use serde_json::Value;
use std::{ffi::c_void, panic::catch_unwind, ptr, slice};

fn transform(input: &[u8], wire: &[u8]) -> Result<(Value, Vec<u8>)> {
    let (kind, fields): (String, Value) = serde_json::from_slice(wire)?;
    let pass = match kind.as_str() {
        "aplib" => crate::split_aplib::run,
        "archives" => crate::split_archives::run,
        "bnd" => crate::split_bnd::run,
        "bsa" => crate::split_bsa::run,
        "decomp" => crate::split_decomp::run,
        "effects" => crate::split_effects::run,
        "falcom" => crate::split_falcom::run,
        "godot" => crate::split_godot::run,
        "indexed" => crate::split_indexed::run,
        "loose" => crate::split_loose::run,
        "lzx" => crate::split_lzx::run,
        "mt" => crate::split_mt::run,
        "networks" => crate::split_networks::run,
        "nlg" => crate::split_nlg::run,
        "noire" => crate::split_noire::run,
        "nvn" => crate::split_nvn::run,
        "phyre" => crate::split_phyre::run,
        "programs" => crate::split_programs::run,
        "rdhs" => crate::split_rdhs::run,
        "resources" => crate::split_resources::run,
        "retro" => crate::split_retro::run,
        "snows" => crate::split_snows::run,
        "snvn" => crate::split_snvn::run,
        "ue3" => crate::split_ue3::run,
        "unity" => crate::split_unity::run,
        "unreal" => crate::split_unreal::run,
        _ => bail!("Unknown shader reader {kind}"),
    };
    pass(input, &fields)
}

#[repr(C)]
struct Buffers {
    json: *const u8,
    json_len: usize,
    data: *const u8,
    data_len: usize,
}

#[repr(C)]
struct Reply {
    buffers: Buffers,
    _json: Vec<u8>,
    _data: Vec<u8>,
}

fn response(input: &[u8], wire: &[u8]) -> Result<Box<Reply>> {
    let (ok, value, data) = match transform(input, wire) {
        Ok((value, data)) => (true, value, data),
        Err(e) => (false, Value::String(format!("{e:#}")), Vec::new()),
    };
    let json = serde_json::to_vec(&(ok, value))?;
    let buffers = Buffers {
        json: json.as_ptr(),
        json_len: json.len(),
        data: data.as_ptr(),
        data_len: data.len(),
    };
    Ok(Box::new(Reply {
        buffers,
        _json: json,
        _data: data,
    }))
}

/// Return a pointer to two borrowed buffers. A null pointer means an internal
/// error. The first buffer contains a JSON success flag and metadata.
///
/// # Safety
/// Both byte ranges must remain readable and immutable for this call. Release
/// each non-null reply once via feo_split_free after copying both buffers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_split_scan(
    input: *const u8,
    len: usize,
    wire: *const u8,
    size: usize,
) -> *mut c_void {
    if (input.is_null() && len != 0) || wire.is_null() || len.max(size) > isize::MAX as usize {
        return ptr::null_mut();
    }
    // SAFETY: caller retains both immutable ranges until we return. Empty
    // memoryviews can legitimately expose a null data pointer.
    let (input, wire) = unsafe {
        (
            if len == 0 {
                &[]
            } else {
                slice::from_raw_parts(input, len)
            },
            slice::from_raw_parts(wire, size),
        )
    };
    match catch_unwind(|| response(input, wire)) {
        Ok(Ok(reply)) => Box::into_raw(reply).cast(),
        _ => ptr::null_mut(),
    }
}

/// # Safety
/// Pass null or a still-live, unmodified result of feo_split_scan exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_split_free(result: *mut c_void) {
    if !result.is_null() {
        // SAFETY: reply ownership transfers back to this library exactly once.
        drop(unsafe { Box::from_raw(result.cast::<Reply>()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_owned_buffers_and_error_paths() -> Result<()> {
        let good = br#"["programs",{"op":"layout","h":0}]"#;
        let bad = br#"["unknown",{}]"#;
        // SAFETY: the two static inputs live through both calls. Metadata is
        // read only while its individual allocation is live.
        unsafe {
            assert!(feo_split_scan(ptr::null(), 1, good.as_ptr(), good.len()).is_null());
            assert!(feo_split_scan(ptr::null(), 0, ptr::null(), 0).is_null());
            feo_split_free(ptr::null_mut());
            let a = feo_split_scan(ptr::null(), 0, good.as_ptr(), good.len());
            let b = feo_split_scan(ptr::null(), 0, bad.as_ptr(), bad.len());
            assert!(!a.is_null() && !b.is_null());
            let read = |p: *mut c_void| {
                let reply = &*p.cast::<Buffers>();
                serde_json::from_slice::<(bool, Value)>(slice::from_raw_parts(
                    reply.json,
                    reply.json_len,
                ))
            };
            let err = read(b)?;
            feo_split_free(b);
            let ok = read(a)?;
            feo_split_free(a);
            assert_eq!(ok, (true, serde_json::json!([0, 0, 144, 144])));
            assert!(!err.0);
            assert_eq!(err.1, "Unknown shader reader unknown");
        }
        Ok(())
    }
}
