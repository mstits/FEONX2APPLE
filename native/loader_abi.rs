// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Multi-module loader for the macOS host. The module array is allocated
// once per session. Guest threads can retain pointers into it, so activation
// changes the lookup order without moving any module.
use core::{
    ffi::{CStr, c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicI32, Ordering::SeqCst},
};
type Ptr = *mut c_void;
type Text = *const c_char;

macro_rules! log {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] ", $fmt, "\0").as_ptr().cast() $(, $arg)*)
    };
}
macro_rules! die {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {{
        dm_log(concat!("[dm] FATAL ", $fmt, "\0").as_ptr().cast() $(, $arg)*);
        std::process::abort()
    }};
}

unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn free(p: Ptr);
    fn calloc(n: usize, len: usize) -> *mut u8;
    fn snprintf(buf: *mut c_char, len: usize, format: Text, ...) -> i32;
    fn sscanf(s: Text, fmt: Text, ...) -> i32;
    fn strlcpy(dst: *mut c_char, src: Text, cap: usize) -> usize;
    fn fopen(path: Text, mode: Text) -> Ptr;
    fn fclose(file: Ptr) -> i32;
    fn fgets(line: *mut c_char, len: i32, file: Ptr) -> *mut c_char;
    static mut g_guest32_base: *mut u8;
}

#[repr(C)]
struct CVar {
    name: [c_char; 32],
    off: usize,
}
#[repr(C)]
struct AliasCut {
    off: usize,
    len: u8,
    orig: [u8; 16],
    cut: [u8; 16],
}
#[repr(C)]
struct Arm32Desc {
    guest_base: u32,
    text_size: u32,
    tr_base: *mut u8,
    tr_off: *const u32,
    name: Text,
    image_size: u32,
    thumb_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Sym64 {
    st_name: u32,
    st_info: u8,
    st_other: u8,
    st_shndx: u16,
    st_value: usize,
    st_size: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Sym32 {
    st_name: u32,
    st_value: u32,
    st_size: u32,
    st_info: u8,
    st_other: u8,
    st_shndx: u16,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Dynamic<T> {
    tag: T,
    value: T,
}

#[repr(C)]
struct Module {
    name: [c_char; 16],
    dir: Text,
    base: *mut u8,
    size: usize,
    guest_size: usize,
    span_slot: *mut u8,
    span_len: usize,
    text_end: usize,
    ro_off: usize,
    data_off: usize,
    key_page_off: usize,
    key_page_size: usize,
    ue_malloc_vt: usize,
    ue_malloc_slot: u32,
    ue_malloc_obj: usize,
    ue_malloc_cut: usize,
    ue_malloc_cut_insn: u32,
    ue_cvar: [CVar; 8],
    n_ue_cvar: i32,
    fps_target_ptr: usize,
    lanoire_render_skip: usize,
    fps_interval_u8: usize,
    fps_mode_u8: usize,
    fps_mode_i32: usize,
    fromsoft_flipper_table: usize,
    fromsoft_flipper_count: u32,
    nlg_limit_ms: usize,
    criterion_mode_off: usize,
    criterion_step_ptr: usize,
    criterion_ticks_off: u32,
    fps_startup_interval: usize,
    fps_cut_mode: usize,
    fps_low_rate_flag: usize,
    fps_target_field: u32,
    fps_target_copies: u8,
    fps_target_f32: i32,
    liquid_render_period: usize,
    cry_maxfps: usize,
    cry_render_period: usize,
    monolith_interval: usize,
    alias_cut: [AliasCut; 32],
    n_alias_cut: i32,
    native_fps_blocked: i32,
    ue_fixed_ptr: usize,
    ue_fixed_field: u32,
    ue_fixed_flag: u32,
    unity_target_fps: usize,
    unity_nvn_count: u32,
    unity_nvn_period: u32,
    unity_nvn_single_vblank: i32,
    unity_qs_ptr: usize,
    unity_qs_idx: u32,
    unity_qs_arr: u32,
    unity_qs_size: u32,
    unity_qs_vsync: u32,
    fps_state_off: usize,
    cheat_state_off: usize,
    step_max: u32,
    render_scale_max: u32,
    fstep_t120: i32,
    movie_native_color_keys: i32,
    patch_off: i64,
    image_size: usize,
    file_image_len: usize,
    patch_len: usize,
    back_off: usize,
    back_len: usize,
    build_id: [c_char; 33],
    key_idx: [u32; 4],
    dynamic: *const Dynamic<usize>,
    symtab: *const Sym64,
    strtab: Text,
    nsym: u32,
    symh: *mut u32,
    symh_mask: u32,
    init: usize,
    init_array: usize,
    init_arraysz: usize,
    fini: usize,
    nro: i32,
    loaded: AtomicI32,
    alone: i32,
    sha256: [u8; 32],
    nro_size: u32,
    pristine: *mut u8,
    pristine_len: usize,
    loads: u32,
    is_arm32: i32,
    guest_base32: u32,
    tr_code_size: u32,
    dyn32: *const Dynamic<u32>,
    symtab32: *const Sym32,
    tr_map: *mut u8,
    tr_map_size: usize,
    tr_off: *mut u32,
    arm32_desc: Arm32Desc,
}

const _: () = {
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, base) == 24 && offset_of!(Module, guest_size) == 40);
    assert!(offset_of!(Module, patch_off) == 2272 && offset_of!(Module, build_id) == 2320);
    assert!(offset_of!(Module, init) == 2424 && offset_of!(Module, fini) == 2448);
    assert!(offset_of!(Module, nro) == 2456 && offset_of!(Module, loaded) == 2460);
    assert!(offset_of!(Module, nro_size) == 2500 && offset_of!(Module, arm32_desc) == 2576);
    assert!(size_of::<Sym64>() == 24 && size_of::<Sym32>() == 16);
};

#[unsafe(no_mangle)]
static mut g_mod: *mut Module = ptr::null_mut();
#[unsafe(no_mangle)]
static mut g_nmod: i32 = 0;
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,__dm_keep")]
static mut g_key18: usize = 0;
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,__dm_keep")]
static mut g_keytls: usize = 0;
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,__dm_keep")]
static mut g_keytlr: usize = 0;
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,__dm_keep")]
static mut g_keygate: usize = 0;
