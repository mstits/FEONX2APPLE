// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Apply a selected frame rate only to registered, active engine timing fields.
//! The first present resolves the policy. No per-frame allocation is needed.
//! A single lock covers discovery, the present callback, and session teardown.
use std::{
    ffi::{CStr, c_char, c_void},
    sync::{
        Mutex,
        atomic::{
            AtomicBool, AtomicU8, AtomicU32, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};

use crate::profile::Game;

// Only the loader's immutable timing descriptors are read. Unrelated and
// concurrently mutable fields stay opaque and must never be borrowed.
#[repr(C)]
struct Variable {
    name: [u8; 32],
    off: usize,
}

#[repr(C)]
struct Module {
    name: [u8; 16],
    _dir: std::mem::MaybeUninit<usize>,
    base: usize,
    size: usize,
    guest_size: usize,
    _span: std::mem::MaybeUninit<[u8; 16]>,
    text_end: usize,
    ro_off: usize,
    data_off: usize,
    _allocation: std::mem::MaybeUninit<[u8; 56]>,
    ue_cvar: [Variable; 8],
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
    _fps_cut_mode: std::mem::MaybeUninit<usize>,
    fps_low_rate_flag: usize,
    fps_target_field: u32,
    fps_target_copies: u8,
    fps_target_f32: i32,
    liquid_render_period: usize,
    cry_maxfps: usize,
    cry_render_period: usize,
    monolith_interval: usize,
    _aliases: std::mem::MaybeUninit<[u8; 1540]>,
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
    _step: std::mem::MaybeUninit<[u8; 48]>,
    file_image_len: usize,
    _patch: std::mem::MaybeUninit<usize>,
    back_off: usize,
    _back_len: std::mem::MaybeUninit<usize>,
    build_id: [u8; 33],
    _runtime: std::mem::MaybeUninit<[u8; 263]>,
}

const _: () = {
    use std::mem::offset_of;
    assert!(size_of::<Variable>() == 40 && offset_of!(Variable, off) == 32);
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, base) == 24 && offset_of!(Module, ue_cvar) == 144);
    assert!(offset_of!(Module, fps_target_ptr) == 472);
    assert!(offset_of!(Module, fps_low_rate_flag) == 576);
    assert!(offset_of!(Module, native_fps_blocked) == 2172);
    assert!(offset_of!(Module, unity_qs_ptr) == 2216);
    assert!(offset_of!(Module, file_image_len) == 2288);
    assert!(offset_of!(Module, build_id) == 2320);
    assert!(offset_of!(Game, fps_target) == 2376);
    assert!(offset_of!(Game, fps_max) == 2380 && offset_of!(Game, ue_fps_cvar) == 2392);
};

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    static mach_task_self_: u32;
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
    fn dm_guest_write_prepare(addr: *mut c_void, len: usize);
    fn dm_game_cur() -> *const Game;
    fn dm_log(fmt: *const c_char, ...);
    fn atoi(text: *const c_char) -> i32;
    fn snprintf(buf: *mut c_char, len: usize, fmt: *const c_char, ...) -> i32;
    fn nvn_fps_high_now() -> i32;
}

macro_rules! log {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {{
        // SAFETY: calls use static format strings and promoted C variadic types.
        unsafe {dm_log($fmt.as_ptr() $(,$arg)*)};
    }}
}

fn mains() -> impl DoubleEndedIterator<Item = *const Module> {
    // SAFETY: after startup, only immutable loader fields are accessed. Do not
    // borrow the module as a whole, as the runtime updates other fields.
    let (mods, n) = unsafe { (g_mod, g_nmod) };
    (0..if mods.is_null() { 0 } else { n }).filter_map(move |i| unsafe {
        let m = mods.add(i as usize);
        (*m).name.starts_with(b"main\0").then_some(m)
    })
}

fn env(name: &str) -> Option<std::ffi::CString> {
    // Own the value while logging it. Environment controls may be updated
    // later in the session by the desktop controller.
    let bytes = std::env::var_os(name)?;
    std::ffi::CString::new(bytes.as_encoded_bytes()).ok()
}

fn read_into(addr: usize, out: &mut [u8]) -> bool {
    if addr < 4096 || addr.checked_add(out.len()).is_none() {
        return false;
    }
    let mut got = 0;
    // SAFETY: only Mach dereferences the source. The output is writable and
    // a partially read range is never used as a complete value.
    let rc = unsafe {
        vm_read_overwrite(
            mach_task_self_,
            addr,
            out.len(),
            out.as_mut_ptr() as usize,
            &mut got,
        )
    };
    rc == 0 && got == out.len()
}

fn read<const N: usize>(addr: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    read_into(addr, &mut bytes).then_some(bytes)
}
fn byte(addr: usize) -> Option<u8> {
    Some(read::<1>(addr)?[0])
}
fn word(addr: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(read(addr)?))
}
fn ptr(addr: usize) -> Option<usize> {
    let value = usize::from_ne_bytes(read(addr)?);
    (value >= 4096).then_some(value)
}

// All stores are to registered fields after a successful Mach read of the
// same address. The host owns their lifetime and must prepare the mapping.
// An unaligned field is invalid even if Mach could read it.
macro_rules! store {
    ($name:ident,$ty:ty,$atomic:ty) => {
        fn $name(addr: usize, value: $ty) -> Option<()> {
            if addr < 4096 || !addr.is_multiple_of(align_of::<$atomic>()) {
                return None;
            }
            let p = addr as *mut $ty;
            // SAFETY: addresses come from the registered guest fields above.
            unsafe {
                dm_guest_write_prepare(p.cast(), size_of::<$ty>());
                <$atomic>::from_ptr(p).store(value, Relaxed);
            }
            Some(())
        }
    };
}
store!(put8, u8, AtomicU8);
store!(put32, u32, AtomicU32);
store!(put64, u64, AtomicU64);

mod fb {
    //! Locate the simulation settings from their reflection records once per image.
    //! Only the sealed instructions are borrowed. Snapshot writable tables via
    //! Mach, and reject conflicting lookups instead of choosing an arbitrary one.
    use super::{dm_log, mains, read, read_into};
    use std::ffi::c_void;

    #[derive(Default)]
    pub(super) struct Fb {
        pub(super) n: i32,
        pub(super) base: usize,
        pub(super) ti: usize,
        pub(super) cache: [usize; 8],
        pub(super) registry: usize,
        pub(super) reg_ptr: usize,
        pub(super) ncache: usize,
        pub(super) off_rate: u32,
        pub(super) off_max: u32,
    }

    unsafe extern "C" {
        fn memmem(
            start: *const c_void,
            len: usize,
            key: *const c_void,
            count: usize,
        ) -> *mut c_void;
    }

    struct Image<'a> {
        base: usize,
        text: &'a [u32],
        ro: usize,
        data: usize,
        file_end: usize,
        end: usize,
        size: usize,
    }

    // The immediate is a signed 21-bit displacement in pages, relative to
    // the page containing the instruction. An addend can cross a page boundary.
    fn address(t: &[u32], i: usize, low: u32) -> Option<usize> {
        let high = ((t[i] >> 29) & 3) | (((t[i] >> 5) & 0x7ffff) << 2);
        let pages = ((high << 11) as i32 >> 11) as isize;
        (((i * 4) & !4095) + low as usize).checked_add_signed(pages * 4096)
    }

    // Only accept a self-contained ADRP/ADD pair with the same register.
    #[inline]
    fn pair(t: &[u32], i: usize, reg: u32) -> Option<usize> {
        if t[i] & 0x9f00_001f != 0x9000_0000 | reg
            || t[i + 1] & 0xffc0_03ff != 0x9100_0000 | reg << 5 | reg
        {
            return None;
        }
        address(t, i, (t[i + 1] >> 10) & 0xfff)
    }

    // Require all matching sites to agree.
    fn unique<T: Eq>(mut entries: impl Iterator<Item = T>) -> Option<T> {
        let first = entries.next()?;
        entries.all(|next| next == first).then_some(first)
    }

    impl Image<'_> {
        fn data_slot(&self, slot: usize) -> bool {
            self.data != 0
                && slot >= self.data
                && slot.is_multiple_of(8)
                && slot <= self.end.saturating_sub(8)
        }

        fn relocated(&self, slot: usize) -> Option<usize> {
            if !self.data_slot(slot) {
                return None;
            }
            let offset = usize::from_le_bytes(read(self.base + slot)?).checked_sub(self.base)?;
            (offset < self.end).then_some(offset)
        }

        fn class(&self, pattern: &[u8]) -> Option<usize> {
            // SAFETY: the loader keeps this initialized image mapped until teardown.
            // Stay within its file-backed portion even for a large lazy BSS.
            let result = unsafe {
                memmem(
                    (self.base + self.ro) as *const c_void,
                    self.file_end - self.ro,
                    pattern.as_ptr().cast(),
                    pattern.len(),
                )
            };
            (!result.is_null()).then(|| result as usize + 1)
        }

        fn fields<const N: usize>(&self, address: usize, names: [&[u8]; N]) -> Option<[u32; N]> {
            let mut fields = [0; N];
            let end = self.base + self.end;
            if address < self.base || address >= end {
                return None;
            }
            for slot in (address..=end.saturating_sub(32)).step_by(32) {
                let bytes = read::<32>(slot)?;
                let name = usize::from_le_bytes(bytes[..8].try_into().ok()?);
                if !(self.base..end).contains(&name) {
                    break;
                }
                let mut buf = [0; 16];
                let n = (end - name).min(buf.len());
                if !read_into(name, &mut buf[..n]) {
                    return None;
                }
                for (index, key) in names.iter().enumerate() {
                    if buf[..n].starts_with(key) {
                        fields[index] = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
                        break;
                    }
                }
            }
            (!fields.contains(&0)).then_some(fields)
        }

        fn record<const N: usize>(
            &self,
            name: usize,
            fields: [&[u8]; N],
        ) -> Option<(usize, [u32; N])> {
            // Scan a page of aligned name pointers per call, then follow the
            // field list only on an exact relocated pointer match.
            let mut block = vec![0; 16384];
            let mut pos = self.ro.next_multiple_of(8);
            let limit = self.end.checked_sub(0x40)? & !7;
            while pos < limit {
                // Avoid reading into another page when the first record after
                // the file-backed tables is already in a sparse BSS mapping.
                let remaining = block.len() - (self.base + pos) % block.len();
                let count = (limit - pos).min(remaining);
                if !read_into(self.base + pos, &mut block[..count]) {
                    return None;
                }
                for (index, bytes) in block[..count].as_chunks::<8>().0.iter().enumerate() {
                    if *bytes != name.to_le_bytes() {
                        continue;
                    }
                    let off = pos + index * 8;
                    let list = usize::from_le_bytes(read(self.base + off + 0x40)?);
                    if let Some(offsets) = self.fields(list, fields) {
                        return Some((off, offsets));
                    }
                }
                pos += count;
            }
            None
        }

        fn registration(&self, record: usize) -> Option<usize> {
            let t = self.text;
            // Common constructor stores the record at the type-info address.
            for i in 0..t.len().saturating_sub(3) {
                let reg = t[i] & 31;
                if pair(t, i, reg) != Some(record) || t[i + 2] & 0xffff_fc1f != 0xf900_0000 | reg {
                    continue;
                }
                let obj = (t[i + 2] >> 5) & 31;
                if let Some(ti) = (i.saturating_sub(6)..i)
                    .rev()
                    .find_map(|k| pair(t, k, obj).filter(|&v| v > 0))
                {
                    return Some(ti);
                }
            }
            // Out-of-line constructor takes the record in x1, the type in x0.
            unique((0..t.len().saturating_sub(3)).filter_map(|i| {
                if pair(t, i, 1)? != record {
                    return None;
                }
                let bl =
                    (i + 2..(i + 8).min(t.len())).find(|&k| t[k] & 0xfc00_0000 == 0x9400_0000)?;
                let low = i.saturating_sub(6);
                let mut ti = None;
                for k in (low..bl).rev() {
                    if k + 1 < bl
                        && let Some(x) = pair(t, k, 0)
                    {
                        ti = Some(x);
                        break;
                    }
                    if t[k] & 0xffe0_ffff == 0xaa00_03e0 {
                        let reg = (t[k] >> 16) & 31;
                        if reg != 31 {
                            ti = (low..k.saturating_sub(1))
                                .rev()
                                .find_map(|j| pair(t, j, reg));
                        }
                        break;
                    }
                }
                ti.filter(|&x| self.relocated(x) == Some(record))
            }))
        }

        fn direct(&self, fb: &mut Fb) {
            let t = self.text;
            for i in 8..t.len().saturating_sub(12) {
                if pair(t, i, 1) != Some(fb.ti) {
                    continue;
                }
                if let Some(cache) = (i - 8..i + 10).find_map(|k| {
                    pair(t, k, 2).filter(|&c| c > 0 && c <= self.size.saturating_sub(8))
                }) && !fb.cache[..fb.ncache].contains(&cache)
                {
                    fb.cache[fb.ncache] = cache;
                    fb.ncache += 1;
                    if fb.ncache == fb.cache.len() {
                        break;
                    }
                }
            }
        }

        // Some callers load the type info from a relocated pointer in x1.
        fn indirect(&self, record: usize) -> Option<(usize, usize)> {
            let t = self.text;
            unique((5..t.len().saturating_sub(1)).filter_map(|i| {
                if t[i] & 0xffc0_03ff != 0xf940_0021 || t[i + 1] & 0xfc00_0000 != 0x9400_0000 {
                    return None;
                }
                let k = i - usize::from(t[i - 1] & 0xffff_fc1f == 0xf940_0000);
                let cache = pair(t, k - 2, 2)?;
                if !self.data_slot(cache)
                    || t[k - 4] & 0x9f00_001f != 0x9000_0001
                    || t[k - 3] & 0xffc0_0000 != 0xf940_0000
                    || t[k - 3] & 31 == 1
                {
                    return None;
                }
                let slot = address(t, k - 4, ((t[i] >> 10) & 0xfff) * 8)?;
                let ti = self.relocated(slot)?;
                (self.relocated(ti) == Some(record)).then_some((ti, cache))
            }))
        }

        // Older registries hash type-info addresses into a bucket table. Verify
        // the divide, remainder and lock sequence before accepting its global.
        fn registry(&self, record: usize) -> Option<(usize, usize)> {
            let t = self.text;
            unique((7..t.len().saturating_sub(6)).filter_map(|i| {
                let (count_load, div, table_load) = (t[i + 2], t[i + 3], t[i + 4]);
                if div & 0xffe0_fc00 != 0x9ac0_0800 || count_load & 0xffff_fc00 != 0xb941_0000 {
                    return None;
                }
                let (ty, count, index) = ((div >> 5) & 31, count_load & 31, div & 31);
                let (object, table) = ((count_load >> 5) & 31, table_load & 31);
                if (div >> 16) & 31 != count
                    || table_load & 0xffff_ffe0 != 0xf940_7c00 | object << 5
                    || t[i + 5] != 0x9b00_8000 | count << 16 | ty << 10 | index << 5 | index
                    || t[i + 6] != 0xf860_7800 | index << 16 | table << 5 | index
                {
                    return None;
                }
                let ti = pair(t, i, ty)?;
                if self.relocated(ti) != Some(record) {
                    return None;
                }
                let (load, lock) = (t[i - 4], t[i - 3] & 31);
                if load & 0xffff_fc1f != 0xf940_0000 | object
                    || t[i - 3] != 0x9102_0000 | object << 5 | lock
                    || t[i - 2] != 0xaa00_03e0 | lock << 16
                    || t[i - 1] & 0xfc00_0000 != 0x9400_0000
                {
                    return None;
                }
                let reg = (load >> 5) & 31;
                let slot = pair(t, i - 6, reg).or_else(|| {
                    if t[i - 5] & 0xffc0_0000 == 0xb940_0000 && t[i - 5] & 31 != reg {
                        pair(t, i - 7, reg)
                    } else {
                        None
                    }
                })?;
                self.data_slot(slot).then_some((ti, slot))
            }))
        }

        fn inline_regulator(&self) -> Option<usize> {
            let t = self.text;
            let mut found = None;
            for i in 5..t.len().saturating_sub(3) {
                let (mov, store, div) = (t[i], t[i + 1], t[i - 1]);
                let reg = (store >> 5) & 31;
                // A pair of rate doubles and the computed scalar step all
                // belong to the same object loaded from a data slot.
                if mov & 0xffff_ffe0 != 0x6f01_f7c0
                    || store != 0x3c80_8000 | reg << 5 | (mov & 31)
                    || div & 0xffe0_fc00 != 0x1e20_1800
                    || t[i + 3] & 0xffe0_ffff != 0xbc20_6800 | reg << 5 | (div & 31)
                    || t[i - 3] != 0xf940_0000 | reg << 5 | reg
                {
                    continue;
                }
                let Some(slot) = pair(t, i - 5, reg).filter(|&slot| self.data_slot(slot)) else {
                    continue;
                };
                if found.is_some_and(|(old, _)| old != slot) {
                    return None;
                }
                found = Some((slot, i * 4));
            }
            found.map(|(slot, site)| log_regulator(slot, site))
        }

        // Follow the object register of the rate store back to an LDR/ADRP.
        fn regulator_slot(&self, j: usize) -> Option<usize> {
            let t = self.text;
            let object = (t[j] >> 5) & 31;
            if object == 31 {
                return None;
            }
            let load = (j.saturating_sub(10)..j)
                .rev()
                .find(|&k| t[k] & 0xffc0_001f == 0xf940_0000 | object)?;
            let reg = (t[load] >> 5) & 31;
            let page = (load.saturating_sub(10)..load)
                .rev()
                .find(|&p| t[p] & 0x9f00_001f == 0x9000_0000 | reg)?;
            let slot = address(t, page, ((t[load] >> 10) & 0xfff) * 8)?;
            (slot != 0 && slot <= self.size.saturating_sub(8)).then_some(slot)
        }

        fn regulator(&self, enable: u32) -> Option<usize> {
            if !(1..0x1000).contains(&enable) {
                return None;
            }
            let t = self.text;
            let mut found = None;
            let mut conflicts = 0i32;
            for (i, &w) in t.iter().enumerate() {
                // The setter is guarded by the reflected Enable byte.
                if w & 0xffff_ffe0 != 0x6f01_f7c0
                    || !t[i.saturating_sub(12)..i]
                        .iter()
                        .any(|&load| load & 0xffff_fc00 == 0x3940_0000 | enable << 10)
                {
                    continue;
                }
                let store = 0x3c80_8000 | (w & 31);
                if let Some(slot) = (i + 1..(i + 9).min(t.len()))
                    .filter(|&j| t[j] & 0xffff_fc1f == store)
                    .find_map(|j| self.regulator_slot(j))
                {
                    match found {
                        Some((old, _)) if old != slot => conflicts += 1,
                        None => found = Some((slot, i * 4)),
                        _ => {}
                    }
                }
            }
            if conflicts > 0 {
                unsafe {
                    dm_log(c"[dm] [RED] main: Frostbite frame regulator: %d globals found; leaving the frame regulator".as_ptr(), conflicts+1);
                }
                return None;
            }
            found.map(|(slot, site)| log_regulator(slot, site))
        }

        fn scan(&self) -> Fb {
            let mut fb = Fb::default();
            let Some(name) = self.class(b"\0SimulationTimeSettings\0") else {
                return fb;
            };
            let Some((record, [rate, max])) =
                self.record(name, [b"ForceSimRate\0", b"MaxSimFps\0"])
            else {
                unsafe {
                    dm_log(c"[dm] [RED] main: Frostbite's SimulationTimeSettings found, but not its ForceSimRate and MaxSimFps fields; leaving the simulation rate".as_ptr());
                }
                return fb;
            };
            fb.off_rate = rate;
            fb.off_max = max;
            if let Some(ti) = self.registration(record) {
                fb.ti = ti;
                self.direct(&mut fb);
            }
            if fb.ncache == 0
                && let Some((ti, cache)) = self.indirect(record)
            {
                fb.ti = ti;
                fb.cache[0] = cache;
                fb.ncache = 1;
            }
            if fb.ncache == 0 {
                let Some((ti, registry)) = self.registry(record) else {
                    unsafe {
                        dm_log(c"[dm] [RED] main: Frostbite's SimulationTimeSettings: no settings lookup found; leaving the simulation rate".as_ptr());
                    }
                    return fb;
                };
                fb.ti = ti;
                fb.registry = registry;
                let Some(slot) = self.inline_regulator() else {
                    unsafe {
                        dm_log(c"[dm] [RED] main: Frostbite's inlined settings lookup has no unique frame regulator; leaving the simulation rate".as_ptr());
                    }
                    return fb;
                };
                fb.reg_ptr = slot;
            }
            fb.base = self.base;
            fb.n = 1;
            unsafe {
                dm_log(c"[dm] main: Frostbite SimulationTimeSettings at main+%#llx (ForceSimRate +%#x, MaxSimFps +%#x), type info main+%#llx, %d instance caches".as_ptr(),record as u64,rate,max,fb.ti as u64,fb.ncache as i32);
            }
            if fb.registry != 0 {
                unsafe {
                    dm_log(
                        c"[dm] main: Frostbite inlined settings registry at [main+%#llx]".as_ptr(),
                        fb.registry as u64,
                    );
                }
            } else if let Some(name) = self.class(b"\0GameRenderSettings\0")
                && let Some((_, [enable])) = self.record(name, [b"Enable\0"])
            {
                fb.reg_ptr = self.regulator(enable).unwrap_or_default();
            }
            fb
        }
    }

    fn log_regulator(slot: usize, site: usize) -> usize {
        unsafe {
            dm_log(
                c"[dm] main: Frostbite frame regulator at [main+%#llx]+0x8 (set at main+%#llx)"
                    .as_ptr(),
                slot as u64,
                site as u64,
            );
        }
        slot
    }

    pub(super) fn find() -> Fb {
        let Some(module) = mains().next_back() else {
            return Fb::default();
        };
        // SAFETY: these immutable loader descriptors remain published until
        // teardown. Do not hold a reference to the mutable module as a whole.
        let (base, size, bytes, ro, data, file, back, blocked) = unsafe {
            (
                (*module).base,
                (*module).size,
                (*module).text_end,
                (*module).ro_off,
                (*module).data_off,
                (*module).file_image_len,
                (*module).back_off,
                (*module).native_fps_blocked,
            )
        };
        let end = if back == 0 { size } else { back };
        if blocked != 0
            || base < 4096
            || !base.is_multiple_of(8)
            || size > isize::MAX as usize
            || base.checked_add(size).is_none()
            || bytes < 4
            || bytes > ro
            || ro >= end
            || end > size
        {
            return Fb::default();
        }
        let file_end = if file > ro { file.min(end) } else { end };
        // SAFETY: map_image seals the aligned text range read-only, and the
        // discovery call completes before any module teardown can unmap it.
        let text = unsafe { std::slice::from_raw_parts(base as *const u32, bytes / 4) };
        Image {
            base,
            text,
            ro,
            data,
            file_end,
            end,
            size,
        }
        .scan()
    }
}

fn log_allowed(n: &mut u8) -> bool {
    if *n >= 8 {
        return false;
    }
    *n += 1;
    true
}

fn ms(target: u32) -> f32 {
    1000.0 / (target as f32) - if target == 60 { 0.5 } else { 0.0 }
}
fn period(target: u32) -> f32 {
    ms(target) * 1e-3
}
fn vsync(target: u32) -> u32 {
    if target >= 60 { 1 } else { 2 }
}
fn active(f: f32) -> bool {
    (1.0 / 120.0..=0.1).contains(&f)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Rate,
    RateI,
    RateD,
    Millis,
    Seconds,
    Vblank,
    Cap,
    Ticks(u32),
    Switch,
    Vsync,
    DefaultTwo,
    Interval,
    Mode,
    ModeI,
}
use Kind::*;

impl Kind {
    // None means that the current value is already right or does not look
    // like an initialized limiter. In particular zero may mean uncapped.
    fn desired(self, raw: u32, target: u32) -> Option<u32> {
        let f = f32::from_bits(raw);
        let want = match self {
            Rate if (10.0..=120.0).contains(&f) => (target as f32).to_bits(),
            Millis if (8.0..=100.0).contains(&f) => ms(target).to_bits(),
            Cap if active(f) && f > period(target) => period(target).to_bits(),
            Seconds | Vblank if active(f) => {
                if self == Vblank && target >= 60 {
                    0
                } else {
                    (1.0 / target as f32).to_bits()
                }
            }
            Ticks(scale) if (scale / 120..=scale / 10).contains(&raw) => scale / target,
            Switch if raw == 0 => 1,
            RateI if (10..=120).contains(&raw) => target,
            Vsync | DefaultTwo if (1..=4).contains(&raw) => vsync(target),
            DefaultTwo if raw == 0 && vsync(target) == 1 => 1,
            Interval if (1..=2).contains(&raw) => vsync(target),
            Mode if raw <= 2 => u32::from(target >= 60) + u32::from(target >= 120),
            ModeI if raw <= 8 => 1 + u32::from(target >= 60) + u32::from(target >= 120),
            _ => return None,
        };
        (raw != want).then_some(want)
    }
}

#[derive(Clone, Copy)]
struct Row {
    name: [u8; 64],
    slot: usize,
    field: usize,
    kind: Kind,
    copies: u8,
    flag: u32,
    logged: u8,
}
impl Row {
    const EMPTY: Self = Self {
        name: [0; 64],
        slot: 0,
        field: 0,
        kind: Rate,
        copies: 1,
        flag: 0,
        logged: 0,
    };
    fn new(label: &[u8], slot: usize, field: usize, kind: Kind, copies: u8) -> Self {
        let mut name = [0; 64];
        let len = label.len().min(name.len() - 1);
        name[..len].copy_from_slice(&label[..len]);
        Self {
            name,
            slot,
            field,
            kind,
            copies,
            ..Self::EMPTY
        }
    }
    fn label(&self) -> *const c_char {
        self.name.as_ptr().cast()
    }

    fn tick(&mut self, base: usize, target: u32, src: *const c_char) -> Option<()> {
        let obj = if self.slot == 0 {
            base
        } else {
            ptr(base.checked_add(self.slot)?)?
        };
        if self.flag != 0
            && byte(obj.checked_add((self.flag >> 8) as usize)?)? & self.flag as u8 == 0
        {
            return None;
        }
        let first = obj.checked_add(self.field)?;
        let width = match self.kind {
            Mode | Interval => 1,
            RateD => 8,
            _ => 4,
        };
        // Up to four u32 copies, or two doubles. Coalesce consecutive reads
        // on the steady path. A guest-write hook may change the later copies,
        // so read those individually after writing. At a guard page retain
        // the original per-field fallback and stop at the first short read.
        let len = self.copies as usize * width;
        let mut words = [0; 16];
        let mut bulk = self.copies > 1 && read_into(first, words.get_mut(..len)?);
        for i in 0..self.copies as usize {
            let addr = first.checked_add(width * i)?;
            let part = &mut words[i * width..(i + 1) * width];
            if !bulk && !read_into(addr, part) {
                break;
            }
            if self.kind == RateD {
                let cur = f64::from_ne_bytes(part.try_into().ok()?);
                if cur == target as f64 || !(10.0..=120.0).contains(&cur) {
                    continue;
                }
                put64(addr, (target as f64).to_bits())?;
                if log_allowed(&mut self.logged) {
                    let suffix = if i == 0 {
                        c" (target)"
                    } else {
                        c" (reported rate)"
                    };
                    log!(
                        c"[dm] main: %s%s %g → %d fps (%s)",
                        self.label(),
                        suffix.as_ptr(),
                        cur,
                        target,
                        src
                    );
                }
            } else {
                let raw = if width == 1 {
                    part[0] as u32
                } else {
                    u32::from_ne_bytes(part.try_into().ok()?)
                };
                let Some(want) = self.kind.desired(raw, target) else {
                    continue;
                };
                if width == 1 {
                    put8(addr, want as u8)?;
                } else {
                    put32(addr, want)?;
                }
                if log_allowed(&mut self.logged) {
                    self.changed(i, raw, want, target, src);
                }
            }
            bulk = false;
        }
        Some(())
    }

    #[cold]
    fn changed(&self, index: usize, old: u32, want: u32, target: u32, src: *const c_char) {
        if matches!(self.kind, Mode | ModeI | Interval) {
            if self.kind == Interval {
                log!(
                    c"[dm] main: %s %u → %u vsyncs (%d fps; %s)",
                    self.label(),
                    old,
                    want,
                    target,
                    src
                );
            } else {
                log!(
                    c"[dm] main: %s %u → %u (%d fps; %s)",
                    self.label(),
                    old,
                    want,
                    target,
                    src
                );
            }
            return;
        }
        let suffix = if self.copies == 1 {
            c""
        } else if self.name.starts_with(b"Unreal ") {
            if index == 0 {
                c" (game thread)"
            } else {
                c" (render thread)"
            }
        } else if index == 0 {
            c""
        } else {
            c" (backup)"
        };
        let mut was = [0; 16];
        let mut now = [0; 24];
        macro_rules! fmt {
            ($buf:ident,$format:literal,$($a:expr),+)=>{{
                // SAFETY: snprintf is bounded by the actual buffer capacity.
                unsafe{snprintf($buf.as_mut_ptr(),$buf.len(),$format.as_ptr(),$($a),+)};
            }};
        }
        let f = f32::from_bits(old) as f64;
        match self.kind {
            Rate => fmt!(was, c"%g", f),
            Millis => fmt!(was, c"%.3f ms", f),
            Seconds | Vblank | Cap => fmt!(was, c"%.5f s", f),
            _ => fmt!(was, c"%u", old),
        }
        match self.kind {
            Millis => fmt!(now, c"%.3f ms (%d fps)", ms(target) as f64, target),
            Seconds | Vblank | Cap if want == 0 => fmt!(now, c"one vblank (%d fps)", target),
            Seconds | Vblank | Cap => {
                fmt!(now, c"%.5f s (%d fps)", f32::from_bits(want) as f64, target)
            }
            Ticks(_) | Switch => fmt!(now, c"%u (%d fps)", want, target),
            Rate | RateI => fmt!(now, c"%u fps", target),
            _ => fmt!(now, c"%u vsyncs", want),
        }
        log!(
            c"[dm] main: %s%s %s → %s (%s)",
            self.label(),
            suffix.as_ptr(),
            was.as_ptr(),
            now.as_ptr(),
            src
        );
    }
}

#[derive(Default)]
struct Quality {
    slot: usize,
    index: usize,
    arr: usize,
    stride: usize,
    field: usize,
    logged: u8,
}
impl Quality {
    fn tick(&mut self, target: u32, src: *const c_char) -> Option<()> {
        let obj = ptr(self.slot)?;
        let level = word(obj.checked_add(self.index)?)?;
        if level > 64 {
            return None;
        }
        let arr = ptr(obj.checked_add(self.arr)?)?;
        let slot = arr
            .checked_add(level as usize * self.stride)?
            .checked_add(self.field)?;
        let cur = word(slot)?;
        let want = Vsync.desired(cur, target)?;
        put32(slot, want)?;
        if log_allowed(&mut self.logged) {
            log!(c"[dm] main: Unity QualitySettings.vSyncCount (level %d) %u → %u vsyncs (%d fps; %s)",level,cur,want,target,src);
        }
        Some(())
    }
}

#[derive(Default)]
struct Clock {
    slot: usize,
    skip: usize,
    field: usize,
    logged: u8,
}
impl Clock {
    fn tick(&mut self, src: *const c_char) -> Option<()> {
        let addr = ptr(self.slot)?.checked_add(self.field)?;
        let cur = f32::from_bits(word(addr)?);
        let skip = byte(self.skip)?;
        let want = (120.0_f64 / 1.001) as f32;
        if !(50.0..=120.0).contains(&cur) || skip > 1 {
            return None;
        }
        if cur != want {
            put32(addr, want.to_bits())?;
        }
        if skip == 0 {
            put8(self.skip, 1)?;
        }
        if (cur != want || skip == 0) && log_allowed(&mut self.logged) {
            log!(
                c"[dm] main: L.A. Noire clock %.3f → %.3f ticks/s, render skip enabled (%s)",
                cur as f64,
                want as f64,
                src
            );
        }
        Some(())
    }
}

#[derive(Default)]
struct Flipper {
    table: usize,
    count: usize,
    logged: u8,
}
impl Flipper {
    fn tick(&mut self, target: u32, src: *const c_char) -> Option<()> {
        let want = period(target);
        let mut bytes = [0; 128];
        let mut bulk = read_into(self.table, bytes.get_mut(..self.count * 4)?);
        let mut changes = 0;
        let mut first = 0.0;
        for i in 0..self.count {
            let addr = self.table.checked_add(4 * i)?;
            let bits = if bulk {
                u32::from_ne_bytes(bytes[4 * i..4 * i + 4].try_into().ok()?)
            } else {
                word(addr)?
            };
            let cur = f32::from_bits(bits);
            if !active(cur) || cur == want {
                continue;
            }
            put32(addr, want.to_bits())?;
            bulk = false;
            if changes == 0 {
                first = cur;
            }
            changes += 1;
        }
        if changes != 0 && log_allowed(&mut self.logged) {
            log!(c"[dm] main: FromSoftware CSFlipper frame time (%d slots, e.g. %.5f s) → %.5f s (%d fps; %s)",changes,first as f64,want as f64,target,src);
        }
        Some(())
    }
}

impl fb::Fb {
    fn lookup(&self, ti: usize) -> Option<usize> {
        let obj = ptr(self.base.checked_add(self.registry)?)?;
        let buckets = ptr(obj.checked_add(0xf8)?)?;
        let count = word(obj.checked_add(0x100)?)? as usize;
        if !(1..=1 << 20).contains(&count) {
            return None;
        }
        let end = usize::from_ne_bytes(read(buckets.checked_add(count * 8)?)?);
        let mut node = ptr(buckets.checked_add((ti % count) * 8)?)?;
        for _ in 0..64 {
            if node == end || node == 0 {
                break;
            }
            let data = read::<24>(node)?;
            if usize::from_ne_bytes(data[..8].try_into().ok()?) == ti {
                return Some(usize::from_ne_bytes(data[8..16].try_into().ok()?));
            }
            node = usize::from_ne_bytes(data[16..].try_into().ok()?);
        }
        None
    }
    fn tick(&self, target: u32, src: *const c_char, logged: &mut u8) -> Option<()> {
        let ti = self.base.checked_add(self.ti)?;
        for &slot in self
            .cache
            .iter()
            .take(if self.registry != 0 { 1 } else { self.ncache })
        {
            let Some(obj) = (if self.registry != 0 {
                self.lookup(ti)
            } else {
                ptr(self.base.checked_add(slot)?)
            }) else {
                continue;
            };
            if obj < 4096 || obj.checked_add(8).and_then(ptr) != Some(ti) {
                continue;
            }
            let ra = obj.checked_add(self.off_rate as usize)?;
            let ma = obj.checked_add(self.off_max as usize)?;
            let (Some(rate), Some(bits)) = (word(ra), word(ma)) else {
                continue;
            };
            let max = f32::from_bits(bits);
            if rate != target {
                put32(ra, target)?;
            }
            if max != target as f32 {
                put32(ma, (target as f32).to_bits())?;
            }
            if (rate != target || max != target as f32) && log_allowed(logged) {
                log!(
                    c"[dm] main: Frostbite simulation rate ForceSimRate %d, MaxSimFps %g → %d (%s)",
                    rate as i32,
                    max as f64,
                    target,
                    src
                );
            }
            return Some(());
        }
        None
    }
}

// The only fixed offsets in the upstream policy. Match the full build ID
// and verify the rewriter's four scale-control sites before enabling it.
#[derive(Clone, Copy)]
struct Resolution {
    base: usize,
    shift: usize,
    minimum: usize,
    display: usize,
    dynamic: bool,
    logged: u8,
}
impl Resolution {
    fn find(base: usize, build: &[u8; 33], blocked: bool) -> Option<Self> {
        let (shift, minimum, display) = match build {
            b"3c10ec35c5ef4c3686b4053afb0e58e7\0" => (0, 0x128e068, 0x192be00),
            b"98397a10419894652f372d4dc1b6fc2c\0" => (0x13c0, 0x128f130, 0x192d600),
            _ => return None,
        };
        Some(Self {
            base,
            shift,
            minimum: base.checked_add(minimum)?,
            display: if blocked {
                0
            } else {
                base.checked_add(display)?
            },
            dynamic: false,
            logged: 0,
        })
    }
    fn verified(&self) -> Option<bool> {
        let origin = self.base.checked_add(self.shift)?;
        let floor = 0x72a7f00c5280000cu64.to_ne_bytes();
        Some(
            word(origin.checked_add(0x9bf568)?)? == 0x1e254c80
                && word(origin.checked_add(0x9bf578)?)? == 0x54000489
                && read(origin.checked_add(0x9bf528)?)? == floor
                && read(origin.checked_add(0x9bf534)?)? == floor,
        )
    }
    fn configure(&mut self) {
        if let Some(e) = env("DM_DYNAMIC_RESOLUTION") {
            match e.as_bytes() {
                b"1" => {
                    if self.verified() == Some(true) {
                        self.dynamic = true;
                    } else {
                        log!(c"[dm] [RED] dynamic resolution needs a verified native scale/UV rewrite; keeping full resolution");
                    }
                }
                b"0" => {}
                _ => log!(
                    c"[dm] [RED] DM_DYNAMIC_RESOLUTION=%s: must be 0 or 1; keeping full resolution",
                    e.as_ptr()
                ),
            }
        }
        let mode = if self.dynamic {
            c"on; native controller, 70–100% scale"
        } else {
            c"off; full resolution"
        };
        log!(
            c"[dm] main: NieR dynamic resolution %s (DM_DYNAMIC_RESOLUTION)",
            mode.as_ptr()
        );
    }
    fn apply(&self) -> Option<()> {
        let pair = read::<8>(self.minimum)?;
        let min = if self.dynamic { 0.7f32 } else { 1.0 };
        if pair[..4] != min.to_ne_bytes() {
            put32(self.minimum, min.to_bits())?;
        }
        if !self.dynamic && pair[4..] != 1.0f32.to_ne_bytes() {
            put32(self.minimum + 4, 1.0f32.to_bits())?;
        }
        Some(())
    }
    fn interval(&mut self, target: u32, src: *const c_char) -> Option<()> {
        let want = vsync(target);
        let mode = self.display.checked_add(0x504)?;
        if let Some(cur @ 0..=1) = word(mode)
            && cur != want - 1
        {
            put32(mode, want - 1)?;
        }
        let addr = ptr(self.display)?.checked_add(0x9c160)?;
        let cur = word(addr)?;
        if (1..=2).contains(&cur) && cur != want {
            put32(addr, want)?;
            if log_allowed(&mut self.logged) {
                log!(
                    c"[dm] main: NieR frame interval %u → %u (%d fps; %s)",
                    cur,
                    want,
                    target,
                    src
                );
            }
        }
        Some(())
    }
}

#[derive(Clone, Copy, Default)]
enum Policy {
    #[default]
    Pending,
    Disabled,
    Native,
    Target(u32, &'static CStr),
}

#[derive(Default)]
struct Session {
    rows: Vec<Row>,
    base: usize,
    missing: bool,
    startup: bool,
    low: usize,
    low_logged: u8,
    unity: Option<(usize, usize)>,
    unity_logged: u8,
    quality: Quality,
    clock: Clock,
    flip: Flipper,
    frost: fb::Fb,
    frost_logged: u8,
    resolution: Option<Resolution>,
    policy: Policy,
}

fn profile_name() -> &'static CStr {
    // SAFETY: the host profile is immutable for the session.
    let p = unsafe { (*dm_game_cur()).ue_fps_cvar };
    if p.is_null() {
        c"t.MaxFPS"
    } else {
        unsafe { CStr::from_ptr(p) }
    }
}

impl Session {
    #[cold]
    fn find() -> Self {
        let mut s = Self::default();
        // Only one main module is valid. Retain the engine's last-main
        // rule for discovery without mixing addresses across descriptors.
        if let Some(m) = mains().next_back() {
            // SAFETY: the host publishes these immutable metadata fields
            // before any frame can be presented, and joins before teardown.
            unsafe { s.describe(m) };
        }
        s.frost = fb::find();
        if s.frost.reg_ptr != 0 {
            s.rows.push(Row::new(
                b"Frostbite frame regulator",
                s.frost.reg_ptr,
                8,
                RateD,
                2,
            ));
        }
        s
    }

    unsafe fn describe(&mut self, m: *const Module) {
        // SAFETY: individually copy the loader descriptors. The variable
        // table is read-only after registration, unlike the module tail.
        unsafe {
            let base = (*m).base;
            let blocked = (*m).native_fps_blocked != 0;
            self.resolution = Resolution::find(base, &(*m).build_id, blocked);
            if blocked {
                dm_log(c"[dm] [RED] main: native frame target disabled: a required timing correction did not match".as_ptr());
                return;
            }
            self.base = base;
            if (*m).fps_startup_interval != 0 {
                self.startup = base
                    .checked_add((*m).fps_startup_interval)
                    .and_then(byte)
                    .is_some_and(|v| v != 0);
            }
            let data = (*m).data_off;
            let size = (*m).guest_size;
            let ro = (*m).ro_off;
            let inside = |o: usize, n: usize| {
                o != 0 && o >= data && o.checked_add(n).is_some_and(|end| end <= size)
            };
            let valid = |o: usize, n: usize| o <= u32::MAX as usize && inside(o, n);
            let constant = |o: usize, n: usize| {
                o != 0
                    && o.is_multiple_of(4)
                    && o >= ro
                    && o.checked_add(n).is_some_and(|end| end <= data)
            };
            let row = |label: &[u8], field: usize, kind| Row::new(label, 0, field, kind, 1);
            let slot = (*m).fps_target_ptr;
            let field = (*m).fps_target_field as usize;
            if (*m).lanoire_render_skip != 0 {
                if (*m).fps_target_f32 != 0
                    && inside(slot, 8)
                    && inside((*m).lanoire_render_skip, 1)
                {
                    self.clock = Clock {
                        slot: base.saturating_add(slot),
                        skip: base.saturating_add((*m).lanoire_render_skip),
                        field,
                        logged: 0,
                    };
                }
            } else {
                let r = if (*m).liquid_render_period != 0 {
                    Some(row(
                        b"Liquid Engine render period",
                        (*m).liquid_render_period,
                        Millis,
                    ))
                } else if valid((*m).fps_interval_u8, 1) {
                    Some(row(
                        b"native frame interval",
                        (*m).fps_interval_u8,
                        Interval,
                    ))
                } else if valid((*m).fps_mode_u8, 1) {
                    Some(row(b"Katana MaxFPSType", (*m).fps_mode_u8, Mode))
                } else if valid((*m).fps_mode_i32, 4) && (*m).fps_mode_i32.is_multiple_of(4) {
                    Some(row(b"Katana FPS mode", (*m).fps_mode_i32, ModeI))
                } else if slot != 0 {
                    let n = match (*m).fps_target_copies {
                        n @ 2..=4 => n,
                        _ => 1,
                    };
                    let kind = if (*m).fps_target_f32 != 0 {
                        Rate
                    } else {
                        RateI
                    };
                    Some(Row::new(b"target frame rate", slot, field, kind, n))
                } else {
                    None
                };
                if let Some(r) = r {
                    self.rows.push(r);
                    if inside((*m).fps_low_rate_flag, 1) {
                        self.low = base.saturating_add((*m).fps_low_rate_flag);
                    }
                }
            }
            let n = (*m).fromsoft_flipper_count as usize;
            if (1..=32).contains(&n) && constant((*m).fromsoft_flipper_table, 4 * n) {
                self.flip = Flipper {
                    table: base.saturating_add((*m).fromsoft_flipper_table),
                    count: n,
                    logged: 0,
                };
            }
            if constant((*m).nlg_limit_ms, 4) {
                self.rows
                    .push(row(b"NLG frame limiter target", (*m).nlg_limit_ms, Millis));
            }
            for (label, o, k) in [
                (&b"CryEngine sys_MaxFPS"[..], (*m).cry_maxfps, RateI),
                (b"CryEngine render period", (*m).cry_render_period, Cap),
            ] {
                if valid(o, 4) && o.is_multiple_of(4) {
                    self.rows.push(row(label, o, k));
                }
            }
            let step = (*m).criterion_step_ptr;
            let ticks = (*m).criterion_ticks_off as usize;
            if ticks != 0 && inside((*m).criterion_mode_off, 4) && inside(step, 8) {
                self.rows.extend([
                    row(b"Criterion 60 fps mode", (*m).criterion_mode_off, Switch),
                    Row::new(
                        b"Criterion frame ticks",
                        step,
                        ticks + 8,
                        Ticks(19_200_000),
                        1,
                    ),
                    Row::new(
                        b"Criterion frame ticks / 10",
                        step,
                        ticks,
                        Ticks(1_920_000),
                        1,
                    ),
                    Row::new(b"Criterion 2D game step", step, 0x30, Seconds, 1),
                    Row::new(b"Criterion 3D game step", step, 0x50, Seconds, 1),
                ]);
            }
            if (*m).monolith_interval != 0 {
                self.rows.push(row(
                    b"Monolith frame interval",
                    (*m).monolith_interval,
                    DefaultTwo,
                ));
            }
            let start = self.rows.len();
            if (*m).ue_fixed_ptr != 0 && (*m).ue_fixed_flag != 0 {
                let mut r = Row::new(
                    b"Unreal fixed frame rate (GEngine->FixedFrameRate)",
                    (*m).ue_fixed_ptr,
                    (*m).ue_fixed_field as usize,
                    Rate,
                    1,
                );
                r.flag = (*m).ue_fixed_flag;
                self.rows.push(r);
            }
            self.missing = (*m).n_ue_cvar > 0;
            let vars = &(*m).ue_cvar;
            for var in vars.iter().take((*m).n_ue_cvar.max(0) as usize) {
                if self.rows.len() - start == 4 {
                    break;
                }
                let Ok(name) = CStr::from_bytes_until_nul(&var.name) else {
                    continue;
                };
                let fps = name == profile_name();
                if !fps && !matches!(name.to_bytes(), b"rhi.SyncInterval" | b"nvn.SyncInterval") {
                    continue;
                }
                if fps {
                    self.missing = false;
                }
                let mut r = Row::new(
                    b"Unreal ",
                    var.off.saturating_add(0x10),
                    0,
                    if fps { Rate } else { Vsync },
                    2,
                );
                r.name[7..7 + name.to_bytes().len()].copy_from_slice(name.to_bytes());
                self.rows.push(r);
            }
            let unity = (*m).unity_target_fps;
            if unity != 0 && !self.rows.iter().any(|r| r.slot == 0 && r.field == unity) {
                self.rows
                    .push(row(b"Unity Application.targetFrameRate", unity, RateI));
            }
            let count = (*m).unity_nvn_count as usize;
            let period = (*m).unity_nvn_period as usize;
            if count != 0 && period != 0 {
                self.rows.push(row(b"Unity NVN vSyncCount", count, Vsync));
                let kind = if (*m).unity_nvn_single_vblank != 0 {
                    self.unity = Some((count, period));
                    Vblank
                } else {
                    Seconds
                };
                self.rows.push(row(b"Unity NVN vblank wait", period, kind));
            }
            if (*m).unity_qs_ptr != 0 && (*m).unity_qs_size != 0 {
                let q = Quality {
                    slot: base.saturating_add((*m).unity_qs_ptr),
                    index: (*m).unity_qs_idx as usize,
                    arr: (*m).unity_qs_arr as usize,
                    stride: (*m).unity_qs_size as usize,
                    field: (*m).unity_qs_vsync as usize,
                    logged: 0,
                };
                dm_log(c"[dm] main: Unity QualitySettings at [main+%#llx], vSyncCount at [+%#x] + [+%#x] * %#x + %#x".as_ptr(),(*m).unity_qs_ptr,q.arr as u32,q.index as u32,q.stride as u32,q.field as u32);
                self.quality = q;
            }
        }
    }
    fn has_limiter(&self) -> bool {
        !self.rows.is_empty()
            || self.resolution.as_ref().is_some_and(|r| r.display != 0)
            || self.frost.n != 0
            || self.quality.slot != 0
            || self.clock.slot != 0
            || self.flip.table != 0
    }

    #[cold]
    fn configure(&mut self) -> Policy {
        if let Some(res) = self.resolution.as_mut() {
            res.configure();
        }
        let active = self.has_limiter();
        if !active && !self.missing {
            return Policy::Disabled;
        }
        let (mut t, src) = if let Some(e) = env("DM_FPS_TARGET") {
            // SAFETY: e is a terminated environment string.
            let mut t = unsafe { atoi(e.as_ptr()) };
            if !matches!(t, 0 | 30 | 60 | 120) {
                log!(c"[dm] [RED] DM_FPS_TARGET=%s: must be 0, 30, 60 or 120; leaving the game's frame limit",e.as_ptr());
                t = 0;
            }
            (t, c"DM_FPS_TARGET")
        } else {
            // SAFETY: the current profile is immutable for the session.
            (
                unsafe { (*dm_game_cur()).fps_target },
                c"game profile fps_target",
            )
        };
        if !matches!(t, 0 | 30 | 60 | 120) {
            t = 0;
        }
        if t == 120 && unsafe { (*dm_game_cur()).fps_max } < 120 {
            log!(c"[dm] [RED] DM_FPS_TARGET=120: this game's speed at 120 fps is not checked (profile fps_max); running at 60");
            t = 60;
        }
        if t != 0 && self.missing {
            log!(c"[dm] [RED] main: Unreal %s not found by the rewriter (ue_cvar.py NAMES; game profile ue_fps_cvar): the game's own frame limit stays",profile_name().as_ptr());
        }
        if !active {
            return Policy::Disabled;
        }
        if t != 0 {
            return Policy::Target(t as u32, src);
        }
        for row in &self.rows {
            if row.kind == Vblank {
                log!(
                    c"[dm] main: %s clears the elapsed-time threshold at native vSyncCount 1 (%s)",
                    row.label(),
                    src.as_ptr()
                );
            } else {
                log!(
                    c"[dm] main: %s left as the game sets it (%s)",
                    row.label(),
                    src.as_ptr()
                );
            }
        }
        let display = self.resolution.as_ref().is_some_and(|r| r.display != 0);
        for (enabled, label) in [
            (display, c"NieR frame interval"),
            (self.frost.n != 0, c"Frostbite simulation rate"),
            (self.quality.slot != 0, c"Unity vSyncCount"),
            (self.flip.table != 0, c"FromSoftware CSFlipper frame time"),
        ] {
            if enabled {
                log!(
                    c"[dm] main: %s left as the game sets it (%s)",
                    label.as_ptr(),
                    src.as_ptr()
                );
            }
        }
        if self.unity.is_some() {
            Policy::Native
        } else {
            Policy::Disabled
        }
    }

    fn native(&mut self) -> Option<()> {
        let (count, period) = self.unity?;
        if word(self.base.checked_add(count)?)? != 1 {
            return None;
        }
        let addr = self.base.checked_add(period)?;
        let cur = f32::from_bits(word(addr)?);
        if active(cur) {
            put32(addr, 0)?;
            if log_allowed(&mut self.unity_logged) {
                log!(
                    c"[dm] main: Unity NVN vblank wait %.5f s → one vblank (native vSyncCount 1)",
                    cur as f64
                );
            }
        }
        Some(())
    }

    fn tick(&mut self) {
        if matches!(self.policy, Policy::Pending) {
            self.policy = self.configure();
        }
        if let Some(r) = self.resolution.as_ref() {
            r.apply();
        }
        let (target, src) = match self.policy {
            Policy::Pending | Policy::Disabled => return,
            Policy::Native => {
                self.native();
                return;
            }
            Policy::Target(rate, src) => (rate, src.as_ptr()),
        };
        // SAFETY: NVN publishes the current hold using an atomic load.
        let target = if target == 120 {
            match unsafe { nvn_fps_high_now() } {
                120 => 120,
                60 => 60,
                _ => return,
            }
        } else {
            target
        };
        if let Some(r) = self.resolution.as_mut()
            && r.display != 0
        {
            r.interval(target, src);
        }
        if self.frost.n != 0 {
            self.frost.tick(target, src, &mut self.frost_logged);
        }
        if self.quality.slot != 0 {
            self.quality.tick(target, src);
        }
        if target == 60 && self.clock.slot != 0 {
            self.clock.tick(src);
        }
        if self.flip.count != 0 {
            self.flip.tick(target, src);
        }
        if self.low != 0
            && let Some(cur @ 0..=1) = byte(self.low)
        {
            let want = u8::from(target < 40);
            if cur != want && put8(self.low, want).is_some() && log_allowed(&mut self.low_logged) {
                log!(
                    c"[dm] main: low-FPS mode flag %u → %u (%d fps; %s)",
                    cur as u32,
                    want as u32,
                    target,
                    src
                );
            }
        }
        for r in &mut self.rows {
            r.tick(self.base, target, src);
        }
    }
}

static STATE: Mutex<Option<Session>> = Mutex::new(None);
// Most applications do not use the engine limiter. Publish this fast path
// only after the first present and clear it under the session lock.
static DISABLED: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
extern "C" fn dm_fps_lock_engine() -> i32 {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = state.get_or_insert_with(Session::find);
    i32::from(s.startup || s.has_limiter())
}
#[unsafe(no_mangle)]
extern "C" fn dm_fps_lock_tick() {
    if DISABLED.load(Acquire) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = state.get_or_insert_with(Session::find);
    s.tick();
    if matches!(s.policy, Policy::Disabled) && s.resolution.is_none() {
        DISABLED.store(true, Release);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_fpslock_teardown() {
    // Drop the complete configuration, including the previous image's
    // low-rate flag and all bounded diagnostics, before the next launch.
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    *state = None;
    DISABLED.store(false, Release);
}

// The host's existing local controller shares the limiter's variable layout.
// Check both aligned copies before preparing a write to either one.
fn set_variable(off: usize, bits: u32, float: bool) {
    for m in mains() {
        // SAFETY: the loader keeps the main image address stable.
        let base = unsafe { (*m).base };
        let obj = base
            .checked_add(off)
            .and_then(|n| n.checked_add(0x10))
            .and_then(ptr);
        let Some(obj) = obj.filter(|a| a.is_multiple_of(4) && read::<8>(*a).is_some()) else {
            let label = if float { c"cvarf" } else { c"cvari" };
            log!(
                c"[dm] DM_CTL: %s main+%#llx: no value pointer yet",
                label.as_ptr(),
                off
            );
            return;
        };
        put32(obj, bits);
        put32(obj + 4, bits);
        if float {
            log!(
                c"[dm] DM_CTL: cvarf main+%#llx = %g (both copies at %#llx)",
                off,
                f32::from_bits(bits) as f64,
                obj
            );
        } else {
            log!(
                c"[dm] DM_CTL: cvari main+%#llx = %d (both copies at %#llx)",
                off,
                bits as i32,
                obj
            );
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_ctl_cvar_f32(off: usize, v: f32) {
    set_variable(off, v.to_bits(), true);
}
#[unsafe(no_mangle)]
extern "C" fn dm_ctl_cvar_i32(off: usize, v: i32) {
    set_variable(off, v as u32, false);
}

#[unsafe(no_mangle)]
extern "C" fn dm_ctl_peek(start: usize, n: i32) {
    let n = n.clamp(0, 64) as usize;
    for i in (0..n).step_by(4) {
        let Some(addr) = start.checked_add(4 * i) else {
            break;
        };
        let mut buf = [0; 16];
        if !read_into(addr, &mut buf[..4 * (n - i).min(4)]) {
            log!(c"[dm] DM_CTL: peek %#llx: not readable", addr);
            break;
        }
        let w: [u32; 4] =
            std::array::from_fn(|k| u32::from_ne_bytes(buf[k * 4..k * 4 + 4].try_into().unwrap()));
        let f = w.map(|v| f32::from_bits(v) as f64);
        log!(
            c"[dm] DM_CTL: peek %#llx: %g %g %g %g (%08x %08x %08x %08x)",
            addr,
            f[0],
            f[1],
            f[2],
            f[3],
            w[0],
            w[1],
            w[2],
            w[3]
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ctl_memdump(start: usize, len: usize, path: *const c_char) {
    use std::{
        ffi::OsStr,
        io::Write,
        os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    };
    if path.is_null() {
        return;
    }
    // SAFETY: the controller's command parser passes a terminated path.
    let name = OsStr::from_bytes(unsafe { CStr::from_ptr(path) }.to_bytes());
    const O_NOFOLLOW: i32 = 0x100;
    let Ok(mut file) = std::fs::File::options()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(name)
    else {
        log!(c"[dm] [RED] DM_CTL: memdump: cannot open %s", path);
        return;
    };
    let mut done = 0;
    let mut buf = vec![0; len.min(65536)];
    while done < len {
        let Some(addr) = start.checked_add(done) else {
            break;
        };
        let n = (len - done).min(buf.len());
        if !read_into(addr, &mut buf[..n]) || file.write_all(&buf[..n]).is_err() {
            break;
        }
        done += n;
    }
    log!(
        c"[dm] DM_CTL: memdump %#llx: %llu of %llu bytes → %s",
        start,
        done,
        len,
        path
    );
}
