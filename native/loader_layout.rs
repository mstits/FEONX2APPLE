// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Rewriter layout, per-module thread slots and frame-step state.
//! The loader owns the descriptors and writes the pages before guest startup.
use super::*;
use crate::profile::Game;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const PAGE_SIZE: usize = 0x4000;
const SLOT_NAMES: [&[u8]; 4] = [
    b"KEY_K18_IDX",
    b"KEY_KTLS_IDX",
    b"KEY_KTLR_IDX",
    b"KEY_KGATE_IDX",
];

unsafe extern "C" {
    fn mprotect(base: Ptr, len: usize, prot: i32) -> i32;
    fn strtoul(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn strtoll(s: Text, end: *mut *mut c_char, base: i32) -> i64;
    fn getenv(key: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn strtof(value: Text, end: *mut *mut c_char) -> f32;
    fn dm_game_cur() -> *const Game;
    fn gate_register(ret: u64, kind: Text, arg: i32, orig: u64);
}

fn parse_hex_bytes(input: &[u8], out: &mut [u8; 16]) -> Option<()> {
    fn digit(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    for (&[hi, lo], byte) in input.as_chunks::<2>().0.iter().zip(out) {
        *byte = (digit(hi)? << 4) | digit(lo)?;
    }
    Some(())
}

unsafe fn alias_cut(m: &mut Module, off: usize, path: Text, line: Text) {
    // SAFETY: The input line is terminated and %39s includes room for a NUL.
    unsafe {
        let mut before = [0; 40];
        let mut after = [0; 40];
        let count = sscanf(
            line,
            c"# %*s %*s %39s %39s".as_ptr(),
            before.as_mut_ptr(),
            after.as_mut_ptr(),
        );
        let orig = CStr::from_ptr(before.as_ptr()).to_bytes();
        let cut = CStr::from_ptr(after.as_ptr()).to_bytes();
        if m.n_alias_cut as usize >= m.alias_cut.len()
            || count != 2
            || orig.len() != cut.len()
            || orig.is_empty()
            || !orig.len().is_multiple_of(2)
            || orig.len() > 32
        {
            die!("%s: bad ALIAS_CUT row: %s", path, line);
        }
        let row = &mut m.alias_cut[m.n_alias_cut as usize];
        row.off = off;
        row.len = (orig.len() / 2) as u8;
        if parse_hex_bytes(orig, &mut row.orig).is_none()
            || parse_hex_bytes(cut, &mut row.cut).is_none()
        {
            die!("%s: bad ALIAS_CUT hex: %s", path, line);
        }
        m.n_alias_cut += 1;
    }
}

#[cold]
unsafe fn old_layout(path: Text) -> ! {
    unsafe {
        die!(
            "%s: the output comes from an old rewriter; rewrite the modules again with dm/tools/patch_nso.py",
            path
        );
    }
}

unsafe fn validate(m: &Module, path: Text, seen: u8) {
    // SAFETY: The loader has initialized the module name and path.
    unsafe {
        if m.is_arm32 != 0 {
            if m.text_end == 0 || m.image_size == 0 || m.file_image_len == 0 || m.tr_code_size == 0
            {
                die!("%s: incomplete 32-bit translator layout header", path);
            }
            if m.fps_cut_mode != 0
                && (m.fps_cut_mode < m.file_image_len
                    || !m.fps_cut_mode.is_multiple_of(PAGE_SIZE)
                    || m.image_size > u32::MAX as usize
                    || m.image_size.checked_sub(PAGE_SIZE) != Some(m.fps_cut_mode))
            {
                die!("%s: invalid 32-bit timing page", path);
            }
            return;
        }
        if m.patch_off == 0
            || !m.key_page_off.is_multiple_of(PAGE_SIZE)
            || m.key_page_size != PAGE_SIZE
            || seen != (1 << SLOT_NAMES.len()) - 1
        {
            old_layout(path);
        }
        let key_end = m.key_page_off.checked_add(m.key_page_size);
        if m.patch_off < 0
            && (m.image_size == 0
                || m.file_image_len == 0
                || !m.file_image_len.is_multiple_of(PAGE_SIZE)
                || !m.patch_off.unsigned_abs().is_multiple_of(PAGE_SIZE as u64)
                || key_end.is_none_or(|end| end > m.image_size))
        {
            die!(
                "%s: patch area before the base, but IMAGE_SIZE / FILE_IMAGE_LEN missing or wrong",
                path
            );
        }
        if (m.back_off != 0 || m.back_len != 0)
            && (m.patch_off >= 0
                || m.back_len == 0
                || !m.back_off.is_multiple_of(PAGE_SIZE)
                || !m.back_len.is_multiple_of(PAGE_SIZE)
                || key_end.is_none_or(|end| end > m.back_off)
                || m.back_off.checked_add(m.back_len) != Some(m.image_size))
        {
            die!(
                "%s: back patch area, but BACK_OFF / BACK_LEN missing or wrong",
                path
            );
        }
        // map_image seals text to the next 16 KiB boundary. Relocations must
        // be able to write data after that point.
        if m.text_end
            .checked_next_multiple_of(PAGE_SIZE)
            .is_none_or(|end| m.data_off < end)
        {
            die!(
                "%s: data at %#llx shares a 16 KB page with code (text ends at %#llx): rewrite the module again with dm/tools/patch_nso.py",
                m.name.as_ptr(),
                m.data_off as u64,
                m.text_end as u64
            );
        }
    }
}

pub(super) unsafe fn read_layout(m: *mut Module, dir: Text) {
    // SAFETY: The caller owns the zero-initialized slot during loading. Keys
    // and lines always come from bounded, NUL-terminated stack buffers.
    unsafe {
        let m = &mut *m;
        let mut path = [0; 1024];
        snprintf(
            path.as_mut_ptr(),
            path.len(),
            c"%s/%s.fixups.tsv".as_ptr(),
            dir,
            m.name.as_ptr(),
        );
        let path = path.as_ptr();
        let f = fopen(path, c"r".as_ptr());
        if f.is_null() {
            die!("open %s", path);
        }
        let mut seen = 0;
        let mut buf = [0; 256];
        let mut key_buf = [0; 48];
        while !fgets(buf.as_mut_ptr(), buf.len() as i32, f).is_null() {
            let line = buf.as_ptr();
            let mut value = 0u64;
            if sscanf(
                line,
                c"# %47s %lx".as_ptr(),
                key_buf.as_mut_ptr(),
                &raw mut value,
            ) != 2
            {
                old_layout(path);
            }
            let key = CStr::from_ptr(key_buf.as_ptr()).to_bytes();
            let v = value as usize;
            match key {
                b"ARCH" => m.is_arm32 = i32::from(matches!(v, 0x32 | 32)),
                b"TR_CODE_SIZE" => m.tr_code_size = v as u32,
                // A patch area before the image has a signed offset.
                b"PATCH_OFF" => m.patch_off = strtoll(line.add(2 + key.len()), ptr::null_mut(), 16),
                b"IMAGE_SIZE" => m.image_size = v,
                b"FILE_IMAGE_LEN" => m.file_image_len = v,
                b"BACK_OFF" => m.back_off = v,
                b"BACK_LEN" => m.back_len = v,
                b"KEY_PAGE_OFF" => m.key_page_off = v,
                b"KEY_PAGE_SIZE" => m.key_page_size = v,
                b"TEXT_END" => m.text_end = v,
                b"RO_OFF" => m.ro_off = v,
                b"DATA_OFF" => m.data_off = v,
                b"FPS_STATE_OFF" => m.fps_state_off = v,
                b"CHEAT_STATE_OFF" => m.cheat_state_off = v,
                b"RENDER_SCALE" => m.render_scale_max = v as u32,
                b"MOVIE_NATIVE_COLOR_KEYS" => m.movie_native_color_keys = i32::from(v == 1),
                b"STEP_MAX" => m.step_max = v as u32,
                b"FRAME_STEP_120" => m.fstep_t120 = i32::from(v != 0),
                b"UE_MALLOC_VT" => m.ue_malloc_vt = v,
                b"UE_MALLOC_SLOT" => m.ue_malloc_slot = v as u32,
                b"UE_MALLOC_OBJ" => m.ue_malloc_obj = v,
                b"UE_MALLOC_CUT" => m.ue_malloc_cut = v,
                b"UE_MALLOC_CUT_INSN" => m.ue_malloc_cut_insn = v as u32,
                b"FPS_TARGET_PTR" => m.fps_target_ptr = v,
                b"LANOIRE_RENDER_SKIP" => m.lanoire_render_skip = v,
                b"FPS_TARGET_FIELD" => m.fps_target_field = v as u32,
                b"FPS_TARGET_F32" => m.fps_target_f32 = i32::from(v == 1),
                b"FPS_TARGET_COPIES" => {
                    m.fps_target_copies = if (1..=4).contains(&v) { v as u8 } else { 0 }
                }
                b"FPS_LOW_RATE_FLAG" => m.fps_low_rate_flag = v,
                b"FPS_INTERVAL_U8" => m.fps_interval_u8 = v,
                b"FPS_MODE_U8" => m.fps_mode_u8 = v,
                b"FPS_MODE_I32" => m.fps_mode_i32 = v,
                b"FROMSOFT_FLIPPER_TABLE" => m.fromsoft_flipper_table = v,
                b"FROMSOFT_FLIPPER_COUNT" => m.fromsoft_flipper_count = v as u32,
                b"NLG_LIMIT_MS" => m.nlg_limit_ms = v,
                b"CRITERION_MODE_OFF" => m.criterion_mode_off = v,
                b"CRITERION_STEP_PTR" => m.criterion_step_ptr = v,
                b"CRITERION_TICKS_OFF" => m.criterion_ticks_off = v as u32,
                b"FPS_STARTUP_INTERVAL" => m.fps_startup_interval = v,
                b"FPS_CUT_MODE" => m.fps_cut_mode = v,
                b"LIQUID_RENDER_PERIOD" => m.liquid_render_period = v,
                b"CRY_MAXFPS" => m.cry_maxfps = v,
                b"CRY_RENDER_PERIOD" => m.cry_render_period = v,
                b"MONOLITH_INTERVAL" => m.monolith_interval = v,
                b"ALIAS_CUT" => alias_cut(m, v, path, line),
                b"NATIVE_FPS_BLOCKED" => m.native_fps_blocked = i32::from(v != 0),
                b"UE_FIXED_RATE_PTR" => m.ue_fixed_ptr = v,
                b"UE_FIXED_RATE_FIELD" => m.ue_fixed_field = v as u32,
                b"UE_FIXED_RATE_FLAG" => m.ue_fixed_flag = v as u32,
                b"UNITY_TARGET_FPS" => m.unity_target_fps = v,
                b"UNITY_NVN_COUNT" => m.unity_nvn_count = v as u32,
                b"UNITY_NVN_PERIOD" => m.unity_nvn_period = v as u32,
                b"UNITY_NVN_SINGLE_VBLANK" => m.unity_nvn_single_vblank = i32::from(v != 0),
                b"UNITY_QS_PTR" => m.unity_qs_ptr = v,
                b"UNITY_QS_IDX" => m.unity_qs_idx = v as u32,
                b"UNITY_QS_ARR" => m.unity_qs_arr = v as u32,
                b"UNITY_QS_SIZE" => m.unity_qs_size = v as u32,
                b"UNITY_QS_VSYNC" => m.unity_qs_vsync = v as u32,
                b"BUILD_ID" => {
                    sscanf(line, c"# %*s %32s".as_ptr(), m.build_id.as_mut_ptr());
                }
                _ => {
                    if let Some(name) = key.strip_prefix(b"UE_CVAR:") {
                        if m.n_ue_cvar as usize >= m.ue_cvar.len()
                            || name.len() >= m.ue_cvar[0].name.len()
                        {
                            die!(
                                "%s: too many Unreal console variables, or too long a name: %s",
                                path,
                                key_buf.as_ptr()
                            );
                        }
                        let row = &mut m.ue_cvar[m.n_ue_cvar as usize];
                        strlcpy(
                            row.name.as_mut_ptr().cast(),
                            key_buf.as_ptr().add(8),
                            row.name.len(),
                        );
                        row.off = v;
                        m.n_ue_cvar += 1;
                    } else if let Some(k) = SLOT_NAMES.iter().position(|&name| name == key) {
                        // Unlike offsets, thread slot indices use decimal.
                        let Some(tab) = CStr::from_ptr(line)
                            .to_bytes()
                            .iter()
                            .rposition(|&b| b == b'\t')
                        else {
                            old_layout(path);
                        };
                        m.key_idx[k] = strtoul(line.add(tab + 1), ptr::null_mut(), 10) as u32;
                        seen |= 1 << k;
                    }
                    // FALLBACK_COUNT and future optional metadata need no action.
                }
            }
        }
        fclose(f);
        validate(m, path, seen);
    }
}

// These C-facing globals are initialized during loading and remain valid until
// all guest threads have stopped. The renderer also reads the target and unit
// atomically from the page (nvn_fstep.h).
#[unsafe(no_mangle)]
static mut dm_fps_state: *mut u8 = ptr::null_mut();
#[unsafe(no_mangle)]
static mut dm_fps_step_max: i32 = 0;
static mut FPS_MODULE: Text = ptr::null();
static mut RENDER_SCALE_MAX: f32 = 1.0;
static mut STEP_120: bool = false;
#[allow(non_upper_case_globals)]
pub(super) static mut g_fps_cut_active: i32 = 0;

pub(super) unsafe fn reset() {
    crate::frame_cap::reset();
    unsafe {
        dm_fps_state = ptr::null_mut();
        dm_fps_step_max = 0;
        FPS_MODULE = ptr::null();
        RENDER_SCALE_MAX = 1.0;
        STEP_120 = false;
        g_fps_cut_active = 0;
    }
}

const SCALE_OFF: usize = 0x10;
const UNIT_OFF: usize = 0x38;
const DYNAMIC_OFF: usize = 0x40;

unsafe fn install_fps_state(m: &Module, key_end: usize) {
    // SAFETY: Verify all fields through the dynamic-resolution word and
    // alignment for the two atomic stores before publishing the page.
    unsafe {
        let off = m.fps_state_off;
        if off < key_end
            || !off.is_multiple_of(align_of::<AtomicU32>())
            || m.size.saturating_sub(off) < DYNAMIC_OFF + size_of::<u32>()
        {
            die!("%s: frame step state page out of range", m.name.as_ptr());
        }
        dm_fps_state = m.base.add(off);
        FPS_MODULE = m.name.as_ptr();
        dm_fps_step_max = m.step_max as i32;
        if m.render_scale_max > 1 {
            RENDER_SCALE_MAX = m.render_scale_max as f32;
        }
        STEP_120 = m.fstep_t120 != 0;
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_fps_cut_active() -> i32 {
    unsafe { g_fps_cut_active }
}

unsafe fn apply_timing(m: &Module, target: i32, env: Text, source: Text) {
    if m.native_fps_blocked != 0 {
        return;
    }
    // SAFETY: These single-byte fields are on the engine timing page.
    unsafe {
        let name = m.name.as_ptr();
        if m.fps_cut_mode != 0 {
            if m.fps_cut_mode >= m.size {
                die!("%s: engine timing page out of range", name);
            }
            m.base.add(m.fps_cut_mode).write(u8::from(target == 60));
            g_fps_cut_active = 1;
            match target {
                60 => log!("%s: 60 fps patch enabled (%s)", name, source),
                0 | 30 => log!(
                    "%s: 60 fps patch off; original 30 fps timing kept (%s)",
                    name,
                    source
                ),
                _ => log!(
                    "[RED] %s: DM_FPS_TARGET=%s: runtime frame-rate patch supports 0, 30 or 60 fps; keeping original timing",
                    name,
                    env
                ),
            }
        }
        if m.fps_startup_interval != 0 {
            if m.fps_startup_interval >= m.size {
                die!("%s: engine timing page out of range", name);
            }
            let interval = match target {
                60 => 1,
                30 => 2,
                _ => 0,
            };
            m.base.add(m.fps_startup_interval).write(interval);
            if interval != 0 {
                log!(
                    "%s: startup frame interval %u vsyncs (%d fps; %s)",
                    name,
                    interval as u32,
                    target,
                    source
                );
            } else if target != 0 {
                log!(
                    "[RED] %s: startup frame interval supports 30 or 60 fps, keeping the game's choice",
                    name
                );
            }
        }
    }
}

unsafe fn render_scale() -> f32 {
    unsafe {
        let rs = getenv(c"DM_RENDER_SCALE".as_ptr());
        if rs.is_null() {
            return 1.0;
        }
        let mut end = ptr::null_mut();
        let scale = strtof(rs, &mut end);
        let hi = RENDER_SCALE_MAX;
        if end == rs || *end != 0 || !(0.5..=hi).contains(&scale) {
            log!(
                "[RED] DM_RENDER_SCALE=%s: must be 0.5 to %.1f; keeping the game's size",
                rs,
                hi as f64
            );
            return 1.0;
        }
        log!(
            "%s: 3D views rendered at %.2f of the game's size (DM_RENDER_SCALE)",
            FPS_MODULE,
            scale as f64
        );
        scale
    }
}

unsafe fn dynamic_resolution() -> u32 {
    unsafe {
        let dr = getenv(c"DM_DYNAMIC_RESOLUTION".as_ptr());
        if dr.is_null() {
            return 0;
        }
        match CStr::from_ptr(dr).to_bytes() {
            b"1" => 1,
            b"0" => 0,
            _ => {
                log!(
                    "[RED] DM_DYNAMIC_RESOLUTION=%s: must be 0 or 1; keeping full resolution",
                    dr
                );
                0
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_fps_state_apply() {
    // SAFETY: Called once the launcher has set its environment, before any
    // guest or renderer uses these pages. Each mapping lasts until teardown.
    unsafe {
        g_fps_cut_active = 0;
        crate::frame_cap::reset();
        let env = getenv(c"DM_FPS_TARGET".as_ptr());
        let (mut target, source) = if env.is_null() {
            ((*dm_game_cur()).fps_target, c"game profile fps_target")
        } else {
            (atoi(env), c"DM_FPS_TARGET")
        };
        for i in 0..g_nmod {
            apply_timing(&*g_mod.add(i as usize), target, env, source.as_ptr());
        }
        let page = dm_fps_state;
        if page.is_null() {
            return;
        }
        let ticks = STEP_120;
        AtomicU32::from_ptr(page.add(UNIT_OFF).cast()).store(if ticks { 120 } else { 0 }, Relaxed);
        match target {
            40 if !ticks => {
                log!(
                    "[RED] DM_FPS_TARGET=40: this build's frame step takes whole vsyncs of 1/60 s only (no FRAME_STEP_120 stub), so 25 ms frames cannot be stepped; using 30"
                );
                target = 30;
            }
            0 | 30 | 40 | 60 => {}
            _ => {
                log!(
                    "[RED] DM_FPS_TARGET=%s: must be 0, 30%s or 60; using the game's own frame step",
                    env,
                    if ticks { c", 40" } else { c"" }.as_ptr()
                );
                target = 0;
            }
        }
        AtomicU32::from_ptr(page.cast()).store((target as f32).to_bits(), Relaxed);
        crate::frame_cap::configure(target, (*dm_game_cur()).fps_target, ticks);
        page.add(SCALE_OFF).cast::<f32>().write(render_scale());
        page.add(DYNAMIC_OFF)
            .cast::<u32>()
            .write(dynamic_resolution());
        let mode = if target == 0 {
            c"as the game sets it"
        } else if ticks {
            c"in ticks of 1/120 s decided by the host"
        } else {
            c"in whole vsyncs decided by the host"
        };
        let mut cap = [0; 32];
        if target != 0 {
            snprintf(
                cap.as_mut_ptr(),
                cap.len(),
                c", capped at %d fps".as_ptr(),
                target,
            );
        }
        log!(
            "%s: frame step %s%s (%s)",
            FPS_MODULE,
            mode.as_ptr(),
            cap.as_ptr(),
            source.as_ptr()
        );
    }
}

pub(super) unsafe fn install_key_page(m: *mut Module) {
    // SAFETY: map_image passes an exclusively writable, page-aligned mapping.
    // Keep references to the page scoped to initialization, before sealing it.
    unsafe {
        let m = &*m;
        let name = m.name.as_ptr();
        if m.size.saturating_sub(m.key_page_off) < m.key_page_size || m.key_page_size != PAGE_SIZE {
            die!("%s: key page out of range", name);
        }
        let key_end = m.key_page_off + m.key_page_size;
        let page = m.base.add(m.key_page_off);
        {
            let slots = std::slice::from_raw_parts_mut(page.cast::<u64>(), PAGE_SIZE / 8);
            slots.fill(0);
            for (index, key) in m
                .key_idx
                .into_iter()
                .zip([g_key18, g_keytls, g_keytlr, g_keygate])
            {
                let Some(slot) = slots.get_mut(index as usize) else {
                    die!("%s: key page out of range", name);
                };
                *slot = (key as u64) * 8;
            }
            for (k, index) in m.key_idx.into_iter().enumerate() {
                if slots[index as usize] == 0 {
                    die!(
                        "%s: key page entry %d is 0 (host key not created) -- the game would read TSD slot 0",
                        name,
                        k as i32
                    );
                }
            }
        }
        const PROT_READ: i32 = 1;
        if mprotect(page.cast(), m.key_page_size, PROT_READ) != 0 {
            die!("%s key page mprotect", name);
        }

        if m.fps_state_off != 0 {
            install_fps_state(m, key_end);
        }
        let timing = [
            m.fps_startup_interval,
            m.liquid_render_period,
            m.fps_cut_mode,
        ];
        let mut pages = timing.into_iter().filter(|&off| off != 0);
        let first = pages.next();
        let cheat = m.cheat_state_off;
        if cheat != 0 {
            let off = if m.fps_state_off != 0 {
                Some(m.fps_state_off)
            } else {
                first
            };
            if !cheat.is_multiple_of(PAGE_SIZE)
                || cheat < key_end
                || m.size.saturating_sub(cheat) < PAGE_SIZE
                || off.is_some_and(|start| cheat.abs_diff(start) < PAGE_SIZE)
            {
                die!(
                    "%s: cheat state page %#llx out of range",
                    name,
                    cheat as u64
                );
            }
            // The first 4 KiB hold disabled slots. Keep the mirror intact.
            m.base.add(cheat).write_bytes(0, 0x1000);
        }
        if let Some(off) = first {
            let patch = if m.patch_off >= 0 {
                m.patch_off as usize
            } else if m.back_off != 0 {
                m.back_off
            } else {
                m.image_size
            };
            if m.fps_state_off != 0
                || pages.next().is_some()
                || off != key_end
                || off > u32::MAX as usize
                || off >= patch
                || m.size.saturating_sub(off) < 4
            {
                die!("%s: engine timing page out of range", name);
            }
            if m.liquid_render_period != 0 {
                m.base.add(off).cast::<f32>().write(1000.0 / 30.0);
            }
        }
    }
}

pub(super) unsafe fn register_gates(m: *mut Module, dir: Text) {
    // SAFETY: The loader owns the module and the dispatcher consumes each
    // bounded kind string synchronously, before the buffer is reused.
    unsafe {
        let m = &*m;
        let mut path = [0; 1024];
        snprintf(
            path.as_mut_ptr(),
            path.len(),
            c"%s/%s.gates.tsv".as_ptr(),
            dir,
            m.name.as_ptr(),
        );
        let file = fopen(path.as_ptr(), c"r".as_ptr());
        let mut count = 0;
        if !file.is_null() {
            let mut line = [0; 256];
            let mut kind = [0; 16];
            let (mut ret, mut arg, mut orig) = (0u64, 0i32, 0u64);
            while !fgets(line.as_mut_ptr(), line.len() as i32, file).is_null() {
                if sscanf(
                    line.as_ptr(),
                    c"%lx %15s %d %lx".as_ptr(),
                    &raw mut ret,
                    kind.as_mut_ptr(),
                    &raw mut arg,
                    &raw mut orig,
                ) == 4
                {
                    gate_register((m.base as u64).wrapping_add(ret), kind.as_ptr(), arg, orig);
                    count += 1;
                }
            }
            fclose(file);
        }
        log!(
            "%s: gates %d patch_off %#llx keys %lu/%lu/%lu/%lu",
            m.name.as_ptr(),
            count,
            m.patch_off as u64,
            g_key18,
            g_keytls,
            g_keytlr,
            g_keygate
        );
    }
}
