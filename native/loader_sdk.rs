// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! SDK identification from the mapped modules. Inspect driver instructions
//! as data. No guest initialization or driver calls are needed.
use super::*;
use core::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::Mutex;

unsafe extern "C" {
    fn memmem(p: *const c_void, n: usize, needle: *const c_void, len: usize) -> Ptr;
}

unsafe fn module_name<'a>(m: *mut Module) -> &'a [u8] {
    // SAFETY: The loader writes a terminated name before publishing a module.
    unsafe { CStr::from_ptr((*m).name.as_ptr()).to_bytes() }
}

fn subsdk_index(name: &[u8]) -> Option<u32> {
    let digits = name.strip_prefix(b"subsdk")?;
    // A module name has room for at most nine digits.
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(digits.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0')))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sdk_modules(out: *mut Ptr, max: i32) -> i32 {
    if max <= 0 || out.is_null() {
        return 0;
    }
    // SAFETY: The module array is stable until teardown. Only read slots
    // already initialized here. Truncate before sorting, preserving ties.
    unsafe {
        let mut n = 0;
        for i in 0..g_nmod {
            let m = g_mod.add(i as usize);
            if module_name(m) == b"sdk" {
                out.add(n).write(m.cast());
                n += 1;
                if n == max as usize {
                    return max;
                }
            }
        }
        let first_sub = n;
        for i in 0..g_nmod {
            let m = g_mod.add(i as usize);
            let Some(index) = subsdk_index(module_name(m)) else {
                continue;
            };
            let mut pos = n;
            while pos > first_sub {
                let prev = out.add(pos - 1).read();
                if subsdk_index(module_name(prev.cast())) <= Some(index) {
                    break;
                }
                out.add(pos).write(prev);
                pos -= 1;
            }
            out.add(pos).write(m.cast());
            n += 1;
            if n == max as usize {
                break;
            }
        }
        n as i32
    }
}

unsafe fn modules() -> impl Iterator<Item = *mut Module> {
    let mut ms = [ptr::null_mut(); 16];
    let n = unsafe { dm_sdk_modules(ms.as_mut_ptr(), ms.len() as i32) };
    ms.into_iter().take(n as usize).map(Ptr::cast)
}

// The version strings can be anywhere from rodata to the end of BSS.
// Avoid constructing a shared slice over the whole writable mapping.
unsafe fn data_end(m: *mut Module) -> usize {
    unsafe {
        if (*m).is_arm32 != 0 {
            (*m).size
        } else {
            (*m).key_page_off.min((*m).size)
        }
    }
}

unsafe fn find(base: *const u8, start: usize, end: usize, needle: &[u8]) -> Option<usize> {
    if base.is_null() || end.checked_sub(start)? < needle.len() {
        return None;
    }
    // SAFETY: start..end lies in the module. memmem returns null or a
    // pointer inside the specified range, even for unterminated data.
    let p = unsafe {
        memmem(
            base.add(start).cast(),
            end - start,
            needle.as_ptr().cast(),
            needle.len(),
        )
    };
    (!p.is_null()).then(|| p.addr() - base.addr())
}

unsafe fn sdk_version(m: *mut Module) -> Option<i32> {
    const TAG: &[u8] = b"_nnSdk-";
    const PREFIX: &[u8] = b"NintendoSDK";
    // SAFETY: Read only within the module, including the optional variant
    // and the decimal field. A version need not end in a NUL byte.
    unsafe {
        let (base, start, end) = ((*m).base, (*m).ro_off, data_end(m));
        let mut cursor = start;
        while let Some(p) = find(base, cursor, end, TAG) {
            cursor = p + TAG.len();
            if p - start < PREFIX.len()
                || !base
                    .add(p - PREFIX.len())
                    .cast::<[u8; PREFIX.len()]>()
                    .read()
                    .eq_ignore_ascii_case(PREFIX)
            {
                continue;
            }
            let mut v = cursor;
            while v < end && (*base.add(v)).is_ascii_alphabetic() {
                v += 1;
            }
            if v > cursor && v < end && *base.add(v) == b'_' {
                v += 1;
            }
            if v == end || !(*base.add(v)).is_ascii_digit() {
                continue;
            }
            let mut major = 0i64;
            while v < end && (*base.add(v)).is_ascii_digit() {
                major = major
                    .saturating_mul(10)
                    .saturating_add(i64::from(*base.add(v) - b'0'));
                v += 1;
            }
            let major = major as i32;
            log!(
                "sdk: NintendoSDK nnSdk-%.*s (major %d, in %s)",
                (end - cursor).min(20) as i32,
                base.add(cursor).cast::<c_char>(),
                major,
                (*m).name.as_ptr()
            );
            return Some(major);
        }
        None
    }
}

// The frequent version queries stay lock-free. Teardown runs after the
// guest threads have stopped, before the module array can be reused.
const UNKNOWN: i64 = i64::MIN;
static MAJOR: AtomicI64 = AtomicI64::new(UNKNOWN);
static OUNCE: AtomicI32 = AtomicI32::new(-1);
static NVN2: Mutex<Option<Option<Nvn2>>> = Mutex::new(None);

pub(super) fn reset() {
    MAJOR.store(UNKNOWN, Relaxed);
    OUNCE.store(-1, Relaxed);
    *NVN2.lock().unwrap() = None;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sdk_major() -> i32 {
    let cached = MAJOR.load(Relaxed);
    if cached != UNKNOWN {
        return cached as i32;
    }
    let mut major = -1;
    unsafe {
        for m in modules() {
            if let Some(found) = sdk_version(m) {
                major = found;
                if major >= 0 {
                    break;
                }
            }
        }
        if major < 0 {
            log!(
                "[RED] sdk: no SDK version string in the SDK modules; SDK-dependent behaviour takes the newer SDKs' side"
            );
        }
    }
    MAJOR.store(i64::from(major), Relaxed);
    major
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sdk_ounce() -> i32 {
    let cached = OUNCE.load(Relaxed);
    if cached >= 0 {
        return cached;
    }
    let found = unsafe {
        modules().any(|m| find((*m).base, (*m).ro_off, data_end(m), b"spec: Ounce").is_some())
    };
    if found {
        unsafe { log!("sdk: built for the Switch 2 (spec: Ounce)") };
    }
    OUNCE.store(found.into(), Relaxed);
    found.into()
}

// ADR and ADRP share a signed 21-bit immediate. ADRP counts 4 KiB pages
// regardless of the host's page size.
fn adr_offset(w: u32) -> i64 {
    let imm = ((w >> 3) & 0x1f_fffc) | ((w >> 29) & 3);
    i64::from((imm << 11) as i32 >> 11)
}

fn adrp_add(pc: i64, page: u32, add: u32) -> i64 {
    (pc & !4095) + adr_offset(page) * 4096 + i64::from((add >> 10) & 0xfff)
}

// Constant cases are MOV W0, #imm16 followed by an unconditional branch.
fn constant_case(mov: u32, branch: u32) -> Option<i32> {
    (mov & 0xffe0001f == 0x52800000 && branch & 0xfc000000 == 0x14000000)
        .then_some(((mov >> 5) & 0xffff) as i32)
}

unsafe fn words<'a>(m: *mut Module, end: usize) -> &'a [u32] {
    // SAFETY: The loader maps aligned text and seals the instructions.
    unsafe {
        if (*m).base.is_null() || end > (*m).size || !(*m).base.cast::<u32>().is_aligned() {
            return &[];
        }
        core::slice::from_raw_parts((*m).base.cast(), end / 4)
    }
}

// NVN 53 uses signed byte offsets from a word table. The minor case must
// return to the same epilogue as the major case.
unsafe fn nvn1_case(m: *mut Module, text: &[u32], p: usize, w: &[u32]) -> Option<i32> {
    if w[4] != 0x528006a0
        || w[5] != 0xd61f0100
        || w[0] & 0x9f00001f != 0x90000009
        || w[1] & 0xffc003ff != 0x91000129
        || w[2] != 0xb8a87928
        || w[3] != 0x8b090108
    {
        return None;
    }
    let table = adrp_add((p * 4) as i64, w[0], w[1]);
    let [major, minor] = unsafe {
        if table < (*m).ro_off as i64
            || table + 8 > (*m).data_off.min((*m).size) as i64
            || table & 3 != 0
        {
            return None;
        }
        (*m).base.add(table as usize).cast::<[i32; 2]>().read()
    };
    let (a, b) = (table + i64::from(major), table + i64::from(minor));
    if a.min(b) < ((p + 6) * 4) as i64 || (a | b) & 3 != 0 {
        return None;
    }
    let major = text.get(a as usize / 4..)?.first_chunk::<4>()?;
    let &[mov, branch] = text.get(b as usize / 4..)?.first_chunk::<2>()?;
    let disp = (branch << 6) as i32 >> 6;
    if *major != [0xa9427bfd, 0xa9414ff4, 0x9100c3ff, 0xd65f03c0]
        || b + 4 + i64::from(disp) * 4 != a
    {
        return None;
    }
    constant_case(mov, branch)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sdk_nvn1_minor() -> i32 {
    unsafe {
        for m in modules() {
            let text = words(m, (*m).text_end);
            let mut cases = text
                .windows(6)
                .enumerate()
                .filter_map(|(p, w)| nvn1_case(m, text, p, w));
            if let Some(minor) = cases.next() {
                return if cases.next().is_some() { -1 } else { minor };
            }
        }
    }
    -1
}

#[derive(Clone, Copy)]
struct Nvn2 {
    module: usize,
    table: usize,
    cases: i64,
    last: usize,
}

unsafe fn nvn2_switch(m: *mut Module) -> Option<Nvn2> {
    let (base, ro, end) = unsafe {
        (
            (*m).base.addr() as i64,
            (*m).ro_off,
            (*m).key_page_off.min((*m).size),
        )
    };
    let text = unsafe { words(m, ro) };
    // Scan eight instructions either side of MOV W0, #231, plus the
    // possible ADD following the final ADRP.
    for (start, window) in text.windows(18).enumerate() {
        if window[8] != 0x52801ce0 {
            continue;
        }
        let (mut table, mut cases, mut last) = (None, None, 0);
        let (mut load_byte, mut branch) = (false, false);
        for (q, pair) in window.windows(2).enumerate() {
            let (w, next) = (pair[0], pair[1]);
            let pc = ((start + q) * 4) as i64;
            if w & 0xffc0001f == 0x7100001f {
                last = ((w >> 10) & 0xfff) as usize;
            } else if w & 0x9f000000 == 0x90000000 && next & 0xffc00000 == 0x91000000 {
                table = Some(adrp_add(base + pc, w, next) - base);
            } else if w & 0x9f000000 == 0x10000000 {
                cases = Some(pc + adr_offset(w));
            } else if w & 0xffe0fc00 == 0x38606800 {
                load_byte = true;
            } else if w & 0xfffffc1f == 0xd61f0000 {
                branch = true;
            }
        }
        if let (Some(table), Some(cases)) = (table, cases)
            && last > 1
            && load_byte
            && branch
            && table >= ro as i64
            && table + (last as i64) < end as i64
        {
            return Some(Nvn2 {
                module: unsafe { m.offset_from_unsigned(g_mod) },
                table: table as usize,
                cases,
                last,
            });
        }
    }
    None
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sdk_nvn2_item(item: u32, out: *mut i32) -> i32 {
    let item = item as usize;
    // Cache a missing switch too. The item table and case bodies remain in
    // the module, so never retain borrowed slices past this call.
    let switch = *NVN2.lock().unwrap().get_or_insert_with(|| unsafe {
        let found = modules().find_map(|m| nvn2_switch(m));
        if dm_sdk_ounce() != 0 && found.is_none() {
            log!("[RED] sdk: NVN2's nvnDeviceGetInteger switch not found; the device answers the newest versions known");
        }
        found
    });
    let Some(s) = switch else { return 0 };
    if item > s.last || out.is_null() {
        return 0;
    }
    // SAFETY: The table through its last item was validated on discovery.
    // Check the selected case within the same mapping before reading it.
    unsafe {
        let m = g_mod.add(s.module);
        let base = (*m).base;
        let pc = s.cases + i64::from(*base.add(s.table + item)) * 4;
        if pc < 0 || pc + 8 > (*m).size as i64 {
            return 0;
        }
        let [mov, branch] = base.add(pc as usize).cast::<[u32; 2]>().read_unaligned();
        let Some(value) = constant_case(mov, branch) else {
            return 0;
        };
        out.write(value);
    }
    1
}

fn swkbd_offset(text: &[u32], sym: &Sym64) -> Option<usize> {
    if sym.st_shndx == 0 || sym.st_value & 3 != 0 || !(16..=0x1000).contains(&sym.st_size) {
        return None;
    }
    let body = text.get(sym.st_value / 4..)?.get(..sym.st_size / 4)?;
    // The offset and length stores must both use the same argument
    // register. Repeated identical stores are unambiguous.
    let mut regs = [None; 2];
    for &w in body {
        let rn = (w >> 5) & 31;
        if w & 0xffc00000 != 0xb9000000 || rn == 31 {
            continue;
        }
        let field = ((w >> 10) & 0xfff) * 4;
        if matches!(field, 0x3c0 | 0x3c4) {
            let reg = &mut regs[((field - 0x3c0) / 4) as usize];
            if reg.replace(rn).is_some_and(|old| old != rn) {
                return None;
            }
        }
    }
    let rn = regs[0]?;
    if regs[1] != Some(rn) {
        return None;
    }
    let mut work = None;
    for &w in body {
        if w & 0xffc00000 != 0xf9400000 || (w >> 5) & 31 != rn {
            continue;
        }
        let offset = ((w >> 10) & 0xfff) as usize * 8;
        if (0x3c8..=0x1000).contains(&offset)
            && work.replace(offset).is_some_and(|old| old != offset)
        {
            return None;
        }
    }
    work
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sdk_swkbd_workbuf_offset() -> usize {
    const SET_16: &CStr = c"_ZN2nn5swkbd14SetInitialTextEPNS0_15ShowKeyboardArgEPKDs";
    const SET_8: &CStr = c"_ZN2nn5swkbd18SetInitialTextUtf8EPNS0_15ShowKeyboardArgEPKc";
    unsafe {
        for m in modules() {
            if (*m).base.is_null()
                || (*m).symtab.is_null()
                || (*m).strtab.is_null()
                || (*m).nsym < 2
                || (*m).text_end == 0
            {
                continue;
            }
            let text = words(m, (*m).text_end);
            let decode = |name: &CStr| {
                let s = module_find_export(m, name.as_ptr());
                if s.is_null() {
                    return None;
                }
                let s = s.read_unaligned();
                let offset = if s
                    .st_value
                    .checked_add(s.st_size)
                    .is_some_and(|end| end <= (*m).text_end)
                {
                    swkbd_offset(text, &s).unwrap_or(0)
                } else {
                    0
                };
                Some(offset)
            };
            match (decode(SET_16), decode(SET_8)) {
                (None, None) => continue,
                (Some(a), Some(b)) if a != b => return 0,
                (Some(value), _) | (_, Some(value)) => return value,
            }
        }
    }
    0
}

pub(super) const LANGUAGE_LIST: &CStr =
    c"_ZN2nn8settings25GetAvailableLanguageCodesEPNS0_12LanguageCodeEi";
pub(super) const LANGUAGE_COUNT: &CStr = c"_ZN2nn8settings29GetAvailableLanguageCodeCountEv";

// Keep both service fallbacks unless one reviewed SDK exports the pair and
// has its own language table. Only the read-only segment qualifies.
pub(super) unsafe fn sdk_has_local_language_list() -> bool {
    const PREFIX: &[u8] = b"FS_ACCESS: { sdk_version: ";
    const REVIEWED: &[&[u8]] = &[
        b"20.5.19, spec: Ounce }",
        b"20.5.25, spec: Ounce }",
        b"21.4.0, spec: Ounce }",
        b"21.4.1, spec: Ounce }",
        b"22.2.8, spec: Ounce }",
        b"22.2.10, spec: Ounce }",
    ];
    unsafe {
        for m in modules() {
            let (mut cursor, end) = ((*m).ro_off, (*m).data_off);
            if cursor >= end
                || end > (*m).size
                || module_sym(m, LANGUAGE_LIST.as_ptr()).is_null()
                || module_sym(m, LANGUAGE_COUNT.as_ptr()).is_null()
            {
                continue;
            }
            while let Some(p) = find((*m).base, cursor, end, PREFIX) {
                cursor = p + PREFIX.len();
                let tail = core::slice::from_raw_parts((*m).base.add(cursor), end - cursor);
                if REVIEWED.iter().any(|version| tail.starts_with(version)) {
                    return true;
                }
            }
        }
    }
    false
}
