//! In-process Mac shader transformations. Each Python worker loads this
//! library once. Calls can run concurrently and never borrow a prior result.
mod abi;
mod alpha;
mod ampere;
mod atomic;
mod batch;
mod build;
mod cache;
mod cache_stage;
mod chain;
mod compile_stages;
mod compiler;
mod discard;
mod entry;
mod extent;
mod facts;
mod feedback;
mod fetch;
mod finish;
mod fragment;
mod geometry;
mod groups;
mod guards;
mod job_plan;
mod logic;
mod loops;
mod mesh;
mod mesh_output;
mod meshstage;
mod metal_cut;
mod metalwa;
mod mtlcache;
mod pch;
mod pools;
mod pull;
mod pvm;
mod reflect;
mod rewrite;
mod rt;
mod rt_build;
mod rt_compile;
mod ryu_decode;
mod ryu_geometry;
mod ryu_header;
mod ryu_resources;
mod side;
mod split;
mod split_aplib;
mod split_archives;
mod split_binary;
mod split_bnd;
mod split_bsa;
mod split_decomp;
mod split_effects;
mod split_falcom;
mod split_godot;
mod split_indexed;
mod split_loose;
mod split_lzx;
mod split_mt;
mod split_networks;
mod split_nlg;
mod split_noire;
mod split_nvn;
mod split_package;
mod split_phyre;
mod split_programs;
mod split_rdhs;
mod split_resources;
mod split_retro;
mod split_scan;
mod split_snows;
mod split_snvn;
mod split_sources;
mod split_ue3;
mod split_unity;
mod split_unreal;
mod storage;
mod tess;
mod vin;
mod vk_containers;
mod vk_geom;
mod vk_layout;
mod vk_viewport;
mod vk_words;
mod wide;
mod wrap;

use anyhow::{Result, bail};
use serde_json::Value;
use std::{
    ffi::{CString, c_char},
    panic::catch_unwind,
    ptr,
};

fn translate(bytes: &[u8]) -> Result<Value> {
    let (stage, action, fields): (String, String, Value) = serde_json::from_slice(bytes)?;
    let pass = match stage.as_str() {
        "abi" => abi::run,
        "chain" => chain::run,
        "compiler" => compiler::run,
        "discard" => discard::run,
        "pvm" => pvm::run,
        "tess" => tess::run,
        "mesh" => mesh::run,
        "mtlcache" => mtlcache::run,
        "pch" => pch::run,
        "alpha" => alpha::run,
        "atomic" => atomic::run,
        "facts" => facts::run,
        "fetch" => fetch::run,
        "extent" => extent::run,
        "finish" => finish::run,
        "geometry" => geometry::run,
        "logic" => logic::run,
        "reflect" => reflect::run,
        "vin" => vin::run,
        "vk_layout" => vk_layout::run,
        "vk_viewport" => vk_viewport::run,
        "wide" => wide::run,
        "wrap" => wrap::run,
        "batch" => batch::run,
        "cache" => cache::run,
        "groups" => groups::run,
        "ryu_resources" => ryu_resources::run,
        "build" => build::run,
        "entry" => entry::run,
        "meshstage" => meshstage::run,
        "metalwa" => metalwa::run,
        "pools" => pools::run,
        "pull" => pull::run,
        "rewrite" => rewrite::run,
        "side" => side::run,
        "split" => split::run,
        "storage" => storage::run,
        "cache_stage" => cache_stage::run,
        "compile_stages" => compile_stages::run,
        "fragment" => fragment::run,
        "guards" => guards::run,
        "loops" => loops::run,
        "mesh_output" => mesh_output::run,
        "rt" => rt::run,
        "rt_build" => rt_build::run,
        "rt_compile" => rt_compile::run,
        _ => bail!("Unknown shader stage {stage}"),
    };
    pass(&action, &fields)
}

/// Run one transformation and return a JSON array containing success and
/// either the result or the error. Null signals an internal failure.
///
/// # Safety
/// The caller keeps the input readable and immutable for this call. Release
/// each non-null result exactly once with feo_shader_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_transform(data: *const u8, len: usize) -> *mut c_char {
    if data.is_null() || len > isize::MAX as usize {
        return ptr::null_mut();
    }
    // SAFETY: the caller owns the immutable byte string throughout the call.
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    catch_unwind(|| {
        let response = match translate(bytes) {
            Ok(value) => (true, value),
            Err(error) => (false, Value::String(format!("{error:#}"))),
        };
        serde_json::to_vec(&response)
            .ok()
            .and_then(|v| CString::new(v).ok())
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// The pointer must be null or the unmodified, live result of exactly one
/// call to feo_shader_transform from this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_free(result: *mut c_char) {
    if !result.is_null() {
        // SAFETY: ownership of the original CString is handed back exactly once.
        drop(unsafe { CString::from_raw(result) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn independent_results_and_errors() {
        // SAFETY: all inputs stay alive until return. Each allocation is
        // examined before its single release on the calling thread.
        unsafe {
            assert!(feo_shader_transform(ptr::null(), 0).is_null());
            feo_shader_free(ptr::null_mut());
            let wire = br#"["missing","test",{}]"#;
            let bad = feo_shader_transform(wire.as_ptr(), wire.len());
            assert!(!bad.is_null());
            let more = feo_shader_transform(b"[".as_ptr(), 1);
            assert!(!more.is_null());
            let reply: (bool, String) =
                serde_json::from_slice(CStr::from_ptr(bad).to_bytes()).unwrap();
            assert!(!reply.0 && reply.1.contains("missing"));
            feo_shader_free(more);
            feo_shader_free(bad);
        }
    }
}
