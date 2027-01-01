// SPDX-License-Identifier: MIT
//! Independent caller of the public vk_spirv.h ABI. Compare every field
//! with the pinned translator, including error paths and optional sources.
use std::{
    ffi::{CStr, c_char, c_void},
    ptr, slice,
};

pub const KEY: &CStr = c"0123456789abcdef";

#[repr(C)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resource {
    kind: u8,
    set: u8,
    slot: u8,
    count: u16,
    binding: u16,
    arg_id: u16,
}

#[repr(C)]
struct RawEntry {
    entry_key: [u8; 17],
    metal_key: [u8; 52],
    stage: i32,
    wg: [u16; 3],
    res: *const Resource,
    nres: i32,
    msl: *const c_char,
    dual: *const c_char,
}

#[repr(C)]
struct RawOutput {
    entries: *const RawEntry,
    count: i32,
    error: [u8; 256],
}

type Translate = unsafe extern "C" fn(*const c_void, usize, *const c_char, *mut RawOutput) -> i32;
type Free = unsafe extern "C" fn(*mut RawOutput);

unsafe extern "C" {
    fn ref_translate(
        code: *const c_void,
        size: usize,
        key: *const c_char,
        out: *mut RawOutput,
    ) -> i32;
    fn ref_free(out: *mut RawOutput);
    fn vk_spirv_translate(
        code: *const c_void,
        size: usize,
        key: *const c_char,
        out: *mut RawOutput,
    ) -> i32;
    fn vk_spirv_free(out: *mut RawOutput);
}

#[derive(Debug, Eq, PartialEq)]
pub struct Entry {
    entry_key: Vec<u8>,
    metal_key: Vec<u8>,
    pub stage: i32,
    pub wg: [u16; 3],
    pub resources: Vec<Resource>,
    msl: Vec<u8>,
    pub dual: Option<Vec<u8>>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Output {
    pub status: i32,
    pub error: Vec<u8>,
    pub entries: Vec<Entry>,
}

pub fn bytes(words: &[u32]) -> &[u8] {
    // SAFETY: u32 has no uninitialized padding.
    unsafe { slice::from_raw_parts(words.as_ptr().cast(), size_of_val(words)) }
}

fn fixed(field: &[u8]) -> Vec<u8> {
    CStr::from_bytes_until_nul(field)
        .unwrap()
        .to_bytes()
        .to_vec()
}

fn translate(code: &[u8], key: Option<&CStr>, run: Translate, free: Free) -> Output {
    // SAFETY: only the two vk_spirv.h implementations use this helper.
    // Read owned entries and strings before calling the paired destructor.
    unsafe {
        let mut raw: RawOutput = std::mem::zeroed();
        let status = run(
            code.as_ptr().cast(),
            code.len(),
            key.map_or(ptr::null(), CStr::as_ptr),
            &mut raw,
        );
        assert_eq!(status, i32::from(raw.count > 0));
        assert_eq!(raw.entries.is_null(), raw.count == 0);
        let mut out = Output {
            status,
            error: fixed(&raw.error),
            entries: vec![],
        };
        for i in 0..usize::try_from(raw.count).unwrap() {
            let e = &*raw.entries.add(i);
            let count = usize::try_from(e.nres).unwrap();
            let resources = if count == 0 {
                vec![]
            } else {
                assert!(!e.res.is_null());
                slice::from_raw_parts(e.res, count).to_vec()
            };
            assert!(!e.msl.is_null());
            out.entries.push(Entry {
                entry_key: fixed(&e.entry_key),
                metal_key: fixed(&e.metal_key),
                stage: e.stage,
                wg: e.wg,
                resources,
                msl: CStr::from_ptr(e.msl).to_bytes().to_vec(),
                dual: (!e.dual.is_null()).then(|| CStr::from_ptr(e.dual).to_bytes().to_vec()),
            });
        }
        free(&mut raw);
        free(&mut raw);
        assert!(raw.entries.is_null() && raw.count == 0);
        out
    }
}

pub fn pinned(words: &[u32], key: Option<&CStr>) -> Output {
    translate(bytes(words), key, ref_translate, ref_free)
}

pub fn adapted(code: &[u8], key: Option<&CStr>) -> Output {
    translate(code, key, vk_spirv_translate, vk_spirv_free)
}

pub fn check_null() {
    // SAFETY: null output and null destructor arguments are supported.
    unsafe {
        vk_spirv_free(ptr::null_mut());
        assert_eq!(
            vk_spirv_translate(ptr::null(), 0, ptr::null(), ptr::null_mut()),
            0
        );
    }
}
