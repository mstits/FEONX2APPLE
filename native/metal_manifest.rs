// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shader metadata and persistent pipeline warm-up lists for the Metal host.
//! Objective-C parameters are borrowed for each call. Object results have
//! +0 ownership in the caller's autorelease pool. The renderer owns and
//! resets the manifest index and its open file during renderer teardown.

use crate::metal_library::{Id, objc_getClass, objc_msgSend, sel_registerName, send, string};
use core::{
    ffi::{CStr, c_char, c_int},
    ptr::{self, null_mut},
    slice,
};

unsafe extern "C" {
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn free(p: Id);
    fn getenv(key: *const c_char) -> *mut c_char;
    fn fopen(name: *const c_char, mode: *const c_char) -> Id;
    fn fputs(text: *const c_char, file: Id) -> c_int;
    fn fflush(file: Id) -> c_int;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_autorelease(obj: Id) -> Id;
}

unsafe fn env(name: &CStr) -> Id {
    unsafe {
        let p = getenv(name.as_ptr());
        if p.is_null() || *p == 0 {
            return null_mut();
        }
        string(CStr::from_ptr(p))
    }
}

unsafe fn adjacent(file: Id, leaf: &CStr) -> Id {
    unsafe {
        let dir = send!(file, c"stringByDeletingLastPathComponent"; Id);
        send!(dir, c"stringByAppendingPathComponent:", Id => string(leaf); Id)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_user_path() -> Id {
    unsafe {
        let explicit = env(c"DM_PSO_USER");
        if explicit.is_null() {
            adjacent(env(c"DM_SAVE"), c"pso_user.tsv")
        } else {
            explicit
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_seed(map: Id) -> Id {
    if map.is_null() {
        return null_mut();
    }
    unsafe {
        let gz = adjacent(map, c"pso_manifest.tsv.gz");
        let files = send!(objc_getClass(c"NSFileManager".as_ptr()), c"defaultManager"; Id);
        if send!(files, c"fileExistsAtPath:", Id => gz; bool) {
            gz
        } else {
            adjacent(map, c"pso_manifest.tsv")
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_manifest_downloaded_path() -> Id {
    unsafe { adjacent(env(c"DM_SAVE"), c"pso_manifest.tsv.gz") }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_file(file: *mut Id, checked: &mut c_int) -> Id {
    unsafe {
        if *checked == 0 {
            *checked = 1;
            let name = send!(pso_user_path(), c"fileSystemRepresentation"; *const c_char);
            if !name.is_null() {
                *file = fopen(name, c"a".as_ptr());
            }
        }
        *file
    }
}

// zlib's public z_stream on 64-bit Darwin. Pass the loaded library's
// version and our structure size so zlib validates its end of the ABI.
#[repr(C)]
struct Stream {
    input: *const u8,
    remaining: u32,
    total_in: usize,
    output: *mut u8,
    available: u32,
    total_out: usize,
    message: *mut c_char,
    state: Id,
    alloc: Id,
    release: Id,
    context: Id,
    kind: c_int,
    adler: usize,
    reserved: usize,
}
const _: () = assert!(size_of::<Stream>() == 112);

#[link(name = "z")]
unsafe extern "C" {
    fn zlibVersion() -> *const c_char;
    fn inflateInit2_(s: *mut Stream, bits: c_int, ver: *const c_char, size: c_int) -> c_int;
    fn inflate(s: *mut Stream, flush: c_int) -> c_int;
    fn inflateReset(s: *mut Stream) -> c_int;
    fn inflateEnd(s: *mut Stream) -> c_int;
}

// NSData keeps the immutable input alive throughout decompression. A
// following member must have its own gzip header, even after an empty one.
unsafe fn inflate_members(s: &mut Stream, output: Id) -> bool {
    let mut scratch = [0u8; 65536];
    loop {
        s.output = scratch.as_mut_ptr();
        s.available = scratch.len() as u32;
        let status = unsafe { inflate(s, 0) };
        let used = scratch.len() - s.available as usize;
        if used > 0 {
            unsafe {
                send!(output, c"appendBytes:length:", *const u8 => scratch.as_ptr(), usize => used; ())
            };
        }
        match status {
            0 => {}
            1 if s.remaining == 0 => return true,
            1 if s.remaining >= 2
                && unsafe { s.input.cast::<[u8; 2]>().read() } == [0x1f, 0x8b]
                && unsafe { inflateReset(s) } == 0 => {}
            _ => return false,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_manifest_read_data(path: Id) -> Id {
    unsafe {
        let raw =
            send!(objc_getClass(c"NSData".as_ptr()), c"dataWithContentsOfFile:", Id => path; Id);
        let n = send!(raw, c"length"; usize);
        let p = send!(raw, c"bytes"; *const u8);
        if n < 2 || p.cast::<[u8; 2]>().read() != [0x1f, 0x8b] {
            return raw;
        }
        let Ok(len) = u32::try_from(n) else {
            return null_mut();
        };
        let cap = n.min(1 << 24) * 4;
        let out =
            send!(objc_getClass(c"NSMutableData".as_ptr()), c"dataWithCapacity:", usize => cap; Id);
        let mut state = core::mem::zeroed::<Stream>();
        if out.is_null()
            || inflateInit2_(&mut state, 47, zlibVersion(), size_of::<Stream>() as i32) != 0
        {
            return null_mut();
        }
        state.input = p;
        state.remaining = len;
        let ok = inflate_members(&mut state, out);
        inflateEnd(&mut state);
        if ok { out } else { null_mut() }
    }
}

unsafe fn decode_utf8(data: Id) -> Id {
    if data.is_null() {
        return null_mut();
    }
    unsafe {
        let raw = send!(objc_getClass(c"NSString".as_ptr()), c"alloc"; Id);
        objc_autorelease(send!(raw, c"initWithData:encoding:", Id => data, usize => 4; Id))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_manifest_read(path: Id) -> Id {
    unsafe { decode_utf8(pso_manifest_read_data(path)) }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct Slot(u64, u64);

impl Slot {
    // These two nonpersistent line fingerprints must stay identical to the
    // renderer. Blank slots use the all-zero pair.
    const SEED: Self = Self(0xcbf2_9ce4_8422_2325, 0x9e37_79b9_7f4a_7c15);

    #[inline(always)]
    fn feed(&mut self, byte: u8) {
        self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        self.1 = (self.1 ^ u64::from(byte)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        self.1 ^= self.1 >> 31;
    }

    #[inline]
    fn finish(self) -> Self {
        if self == Self::default() {
            Self(1, 0)
        } else {
            self
        }
    }

    // Rows of equal length can be processed together. Insert them in
    // input order to preserve collision placement and capacity changes.
    #[inline]
    fn batch(rows: [&[u8]; 4]) -> [Self; 4] {
        let width = rows[0].len();
        if rows[1..].iter().any(|r| r.len() != width) {
            return rows.map(Self::line);
        }
        let mut result = [Self::SEED; 4];
        for i in 0..width {
            for (cell, row) in result.iter_mut().zip(rows) {
                cell.feed(row[i]);
            }
        }
        result.map(Self::finish)
    }

    #[inline]
    fn line(text: &[u8]) -> Self {
        let mut result = Self::SEED;
        for &byte in text {
            result.feed(byte);
        }
        result.finish()
    }

    #[inline]
    fn insert(self, table: &mut [Self]) -> bool {
        let mask = table.len() - 1;
        let mut i = self.0 as usize & mask;
        loop {
            let cell = &mut table[i];
            if *cell == Self::default() {
                *cell = self;
                return true;
            }
            if *cell == self {
                return false;
            }
            i = (i + 1) & mask;
        }
    }
}

#[repr(C)]
struct Seen {
    data: *mut Slot,
    capacity: usize,
    count: usize,
    initialized: i32,
}

impl Seen {
    // The table is only accessed on the submit thread. Allocate with
    // calloc because the normal renderer teardown releases it with free.
    #[cold]
    unsafe fn grow(&mut self) -> bool {
        let n = if self.capacity == 0 {
            131072
        } else {
            self.capacity * 2
        };
        unsafe {
            let new = calloc(n, size_of::<Slot>()).cast::<Slot>();
            if new.is_null() {
                return false;
            }
            if !self.data.is_null() {
                let slots = slice::from_raw_parts_mut(new, n);
                for &value in slice::from_raw_parts(self.data, self.capacity) {
                    if value != Slot::default() {
                        value.insert(slots);
                    }
                }
                free(self.data.cast());
            }
            self.data = new;
            self.capacity = n;
        }
        true
    }

    #[inline]
    unsafe fn add(&mut self, line: Slot) -> bool {
        if (self.count + 1) * 2 >= self.capacity && !unsafe { self.grow() } {
            // Under memory pressure retain the demand even if duplicated.
            return true;
        }
        let cells = unsafe { slice::from_raw_parts_mut(self.data, self.capacity) };
        let added = line.insert(cells);
        self.count += usize::from(added);
        added
    }

    unsafe fn load(&mut self, path: Id) {
        if path.is_null() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let data = pso_manifest_read_data(path);
            let len = send!(data, c"length"; usize);
            if len != 0 {
                let bytes = slice::from_raw_parts(send!(data, c"bytes"; *const u8), len);
                let mut rows = [&[][..]; 4];
                let mut used = 0;
                for line in bytes.split(|&b| b == b'\n') {
                    let line = line.strip_suffix(b"\r").unwrap_or(line);
                    if line.is_empty() || line[0] == b'#' {
                        continue;
                    }
                    rows[used] = line;
                    used += 1;
                    if used == rows.len() {
                        for cell in Slot::batch(rows) {
                            self.add(cell);
                        }
                        used = 0;
                    }
                }
                for line in &rows[..used] {
                    self.add(Slot::line(line));
                }
            }
            objc_autoreleasePoolPop(pool);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_record(
    seen: &mut Seen,
    map: Id,
    limited: c_int,
    file: Id,
    text: *const c_char,
) {
    unsafe {
        if seen.initialized == 0 {
            seen.initialized = 1;
            // Interrupted warm-up promotes community rows to the user's
            // higher-priority file as soon as a draw actually needs them.
            if limited == 0 {
                let seed = feo_manifest_seed(map);
                let dl = pso_manifest_downloaded_path();
                seen.load(seed);
                if !dl.is_null()
                    && (seed.is_null() || !send!(dl, c"isEqualToString:", Id => seed; bool))
                {
                    seen.load(dl);
                }
            }
            seen.load(pso_user_path());
        }
        let raw = CStr::from_ptr(text).to_bytes();
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        if !line.is_empty() && seen.add(Slot::line(line)) {
            fputs(text, file);
            fflush(file);
        }
    }
}

unsafe fn elements(array: Id) -> impl ExactSizeIterator<Item = Id> {
    let len = unsafe { send!(array, c"count"; usize) };
    (0..len).map(move |i| unsafe { send!(array, c"objectAtIndex:", usize => i; Id) })
}

unsafe fn split(text: Id, delim: &CStr) -> Id {
    unsafe { send!(text, c"componentsSeparatedByString:", Id => string(delim); Id) }
}

unsafe fn append(text: Id, suffix: Id) -> Id {
    unsafe { send!(text, c"stringByAppendingString:", Id => suffix; Id) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn table_head_ok(mut actual: Id, want: Id) -> bool {
    unsafe {
        if actual.is_null() {
            return false;
        }
        if send!(actual, c"hasSuffix:", Id => string(c"\r"); bool) {
            let n = send!(actual, c"length"; usize);
            actual = send!(actual, c"substringToIndex:", usize => n - 1; Id);
        }
        send!(actual, c"isEqualToString:", Id => want; bool)
            || send!(actual, c"hasPrefix:", Id => append(want, string(c" ")); bool)
    }
}

#[repr(C)]
struct Tables {
    game: Id,
    inputs: Id,
    full: Id,
    extents: Id,
}

#[repr(C)]
struct Range {
    location: usize,
    length: usize,
}

unsafe fn load_table(file: Id, header: Id, full: bool) -> Id {
    if file.is_null() {
        return null_mut();
    }
    unsafe {
        let ns = objc_getClass(c"NSString".as_ptr());
        let text = send!(ns, c"stringWithContentsOfFile:encoding:error:", Id => file, usize => 4, *mut Id => null_mut(); Id);
        let lines = split(text, c"\n");
        if !table_head_ok(send!(lines, c"firstObject"; Id), header) {
            return null_mut();
        }
        let hash = string(c"#");
        if full {
            let set = send!(objc_getClass(c"NSMutableSet".as_ptr()), c"set"; Id);
            let space = send!(objc_getClass(c"NSCharacterSet".as_ptr()), c"whitespaceAndNewlineCharacterSet"; Id);
            for line in elements(lines) {
                if send!(line, c"length"; usize) == 0
                    || send!(line, c"hasPrefix:", Id => hash; bool)
                {
                    continue;
                }
                let name = send!(line, c"stringByTrimmingCharactersInSet:", Id => space; Id);
                send!(set, c"addObject:", Id => name; ());
            }
            set
        } else {
            let map = send!(objc_getClass(c"NSMutableDictionary".as_ptr()), c"dictionary"; Id);
            let tab = string(c"\t");
            for line in elements(lines) {
                if send!(line, c"hasPrefix:", Id => hash; bool) {
                    continue;
                }
                let pos = send!(line, c"rangeOfString:", Id => tab; Range);
                if pos.length == 0 {
                    continue;
                }
                let key = send!(line, c"substringToIndex:", usize => pos.location; Id);
                let value = send!(line, c"substringFromIndex:", usize => pos.location + 1; Id);
                send!(map, c"setObject:forKey:", Id => value, Id => key; ());
            }
            map
        }
    }
}

// Preserve the renderer's path resolution, including an entry in a
// packed image. A table is usable only when the build stamp agrees.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_tables(
    map: Id,
    dir: Id,
    chain: *const c_char,
    read: unsafe extern "C" fn(Id) -> Id,
) -> Tables {
    unsafe {
        let stamp = decode_utf8(read(append(dir, string(c"/inputs.tsv"))));
        let mut game = null_mut();
        let mut inputs = null_mut();
        let game_field = string(c"game");
        let input_field = string(c"inputs");
        for row in elements(split(stamp, c"\n")) {
            let fields = split(row, c"\t");
            if send!(fields, c"count"; usize) != 2 {
                continue;
            }
            let first = send!(fields, c"firstObject"; Id);
            let last = send!(fields, c"lastObject"; Id);
            if send!(first, c"isEqual:", Id => game_field; bool) {
                game = last;
            }
            if send!(first, c"isEqual:", Id => input_field; bool) {
                inputs = last;
            }
        }
        let prefix = append(string(c"# chain b-"), string(CStr::from_ptr(chain)));
        let header = append(
            append(prefix, string(c" inputs ")),
            if inputs.is_null() {
                string(c"-")
            } else {
                inputs
            },
        );
        let full = load_table(adjacent(map, c"c1_full.tsv"), header, true);
        let extents = load_table(adjacent(map, c"cb_extent.tsv"), header, false);
        Tables {
            game,
            inputs,
            full,
            extents,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn stage_of(stage: Id) -> c_int {
    let s = unsafe { send!(stage, c"UTF8String"; *const c_char) };
    if s.is_null() {
        return -1;
    }
    match unsafe { CStr::from_ptr(s) }.to_bytes() {
        b"vertex" => 0,
        b"pixel" => 1,
        b"geometry" => 2,
        b"hull" | b"task" => 3,
        b"domain" | b"mesh" => 4,
        b"compute" => 5,
        b"raytracing" => 6,
        _ => -1,
    }
}

// Match the renderer's signed decimal scanf conversions. The number
// consumes leading whitespace and may be followed by additional fields.
fn decimal(mut text: &[u8]) -> Option<(i32, &[u8])> {
    while text.first().is_some_and(u8::is_ascii_whitespace) {
        text = &text[1..];
    }
    let negative = text.first() == Some(&b'-');
    if matches!(text.first(), Some(b'-' | b'+')) {
        text = &text[1..];
    }
    if !text.first()?.is_ascii_digit() {
        return None;
    }
    let mut value = 0i64;
    while let [b @ b'0'..=b'9', rest @ ..] = text {
        value = value.saturating_mul(10).saturating_add(i64::from(b - b'0'));
        text = rest;
    }
    Some(((if negative { -value } else { value }) as i32, text))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_extents(table: Id, mut name: Id, readonly: &mut u32) -> *mut u32 {
    unsafe {
        if send!(name, c"hasSuffix:", Id => string(c"_b"); bool) {
            let n = send!(name, c"length"; usize);
            name = send!(name, c"substringToIndex:", usize => n - 2; Id);
        }
        let ext = send!(table, c"objectForKey:", Id => name; Id);
        let data = send!(ext, c"UTF8String"; *const c_char);
        if data.is_null() {
            return null_mut();
        }
        let mut result = ptr::null_mut::<u32>();
        for field in CStr::from_ptr(data).to_bytes().split(|&b| b == b' ') {
            if let Some(storage) = field.strip_prefix(b"s") {
                if let Some((r @ 0..=31, _)) = decimal(storage) {
                    *readonly |= 1 << r;
                }
            } else if let Some((r @ 0..=15, tail)) = decimal(field)
                && let Some((n, _)) = tail.strip_prefix(b":").and_then(decimal)
                && n > 0
            {
                if result.is_null() {
                    result = calloc(16, size_of::<u32>()).cast();
                }
                if !result.is_null() {
                    result.add(r as usize).write(n as u32);
                }
            }
        }
        result
    }
}

use core::ffi::c_void;
unsafe extern "C" {
    fn objc_getAssociatedObject(object: Id, key: *const c_void) -> Id;
    fn objc_setAssociatedObject(object: Id, key: *const c_void, value: Id, policy: usize);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
}

// Keep the index ordering synchronized with FC_HOST_* in the renderer.
// Clang asserts each ABI number against dmsh_abi.h when staging.
const BORDER: usize = 216;
const BZ: usize = 217;
const ROUND: usize = 221;
const BIAS: usize = 222;
const POOL: usize = 218;
const SPARSE: usize = 219;
const FITS: usize = 223;
const WIDE: usize = 236;
const MWA: usize = 220;
const DYNAMIC: u32 = 1 << 31;
const BOOL: usize = 53;
const INT: usize = 29;
const UINT: usize = 33;

#[unsafe(no_mangle)]
unsafe extern "C" fn fc_host_mask(dictionary: Id) -> u32 {
    unsafe {
        let mut mask = 0;
        for value in elements(send!(dictionary, c"allValues"; Id)) {
            mask |= match send!(value, c"index"; usize) {
                BORDER => 1,
                BZ => 2,
                ROUND => 4,
                BIAS => 8,
                POOL => 16,
                SPARSE => 32,
                FITS => 64,
                WIDE => 128,
                MWA => 256,
                _ => 1 << 31,
            };
        }
        mask
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_constant(
    cv: Id,
    key: *const c_void,
    index: usize,
    kind: usize,
    value: u32,
) {
    unsafe {
        // Bool consumes the low byte on little-endian Apple silicon.
        send!(cv, c"setConstantValue:type:atIndex:", *const u32 => &value, usize => kind, usize => index; ());
        let mut map = objc_getAssociatedObject(cv, key);
        if map.is_null() {
            map = send!(objc_getClass(c"NSMutableDictionary".as_ptr()), c"dictionary"; Id);
            objc_setAssociatedObject(cv, key, map, 1);
        }
        let number = objc_getClass(c"NSNumber".as_ptr());
        let (tag, boxed) = match kind {
            BOOL => (
                c"ConstantBool",
                send!(number, c"numberWithBool:", bool => value != 0; Id),
            ),
            INT => (
                c"ConstantInt",
                send!(number, c"numberWithInt:", i32 => value as i32; Id),
            ),
            _ => (
                c"ConstantUInt",
                send!(number, c"numberWithUnsignedInt:", u32 => value; Id),
            ),
        };
        let fields = [string(tag), boxed];
        let pair = send!(objc_getClass(c"NSArray".as_ptr()), c"arrayWithObjects:count:", *const Id => fields.as_ptr(), usize => 2; Id);
        let position = send!(number, c"numberWithUnsignedInteger:", usize => index; Id);
        send!(map, c"setObject:forKey:", Id => pair, Id => position; ());
    }
}

type Mwa = unsafe extern "C" fn() -> i32;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_defaults(cv: Id, key: *const c_void, mask: u32, mwa: Mwa) {
    unsafe {
        for (bit, index, ty, value) in [
            (2, BZ, UINT, DYNAMIC),
            (4, ROUND, UINT, DYNAMIC),
            (8, BIAS, BOOL, 0),
            (16, POOL, BOOL, 0),
            (32, SPARSE, BOOL, 0),
            (64, FITS, UINT, 0),
            (128, WIDE, BOOL, 0),
        ] {
            if mask & bit != 0 {
                feo_manifest_constant(cv, key, index, ty, value);
            }
        }
        if mask & 256 != 0 {
            feo_manifest_constant(cv, key, MWA, BOOL, u32::from(mwa() != 0));
        }
    }
}

// Apply only supported per-pipeline overrides. Preserve a previously
// specialized descriptor's constants, including its MWA value.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_specialize(
    mut cv: Id,
    key: *const c_void,
    mask: u32,
    off: u64,
    sb: u32,
    mwa: Mwa,
) -> Id {
    let mut applied = false;
    let requested = off as u32;
    for (enabled, bit, index, ty, value) in [
        (requested & 1, 1, BORDER, BOOL, 1),
        (requested & 2, 8, BIAS, BOOL, 1),
        (requested & 4, 16, POOL, BOOL, 1),
        (requested & 8, 32, SPARSE, BOOL, 1),
        (sb, 64, FITS, UINT, sb),
        (requested & 32, 128, WIDE, BOOL, 1),
        (requested & 64, 2, BZ, UINT, (off >> 8) as u32 & 0xffff),
        (
            requested & 128,
            4,
            ROUND,
            UINT,
            (off >> 24) as u32 & 0xffffff,
        ),
    ] {
        if enabled == 0 || mask & bit == 0 {
            continue;
        }
        unsafe {
            if cv.is_null() {
                cv = objc_autorelease(
                    send!(objc_getClass(c"MTLFunctionConstantValues".as_ptr()), c"new"; Id),
                );
                if cv.is_null() {
                    return null_mut();
                }
                if mask & 256 != 0 {
                    feo_manifest_constant(cv, key, MWA, BOOL, u32::from(mwa() != 0));
                }
            }
            feo_manifest_constant(cv, key, index, ty, value);
            applied = true;
        }
    }
    if applied { cv } else { null_mut() }
}

// Record prior failures by stage combination. Only a single-stage
// failure marks the individual shader, keeping other partners eligible.
use crate::metal_helpers::{Map, nvn_hm_get, nvn_hm_put};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_sparse(
    map: *mut Map,
    lock: *mut u32,
    functions: &[Id; 3],
    sparse: unsafe extern "C" fn(Id) -> i32,
    identify: unsafe extern "C" fn(Id) -> u64,
    mark: i32,
) -> i32 {
    unsafe {
        let mut keys = [0u64; 4];
        let mut n = 1;
        let mut combined = 0x517c_c1b7_2722_0a95;
        for &f in functions {
            if sparse(f) == 0 {
                continue;
            }
            let id = identify(f);
            if id == 0 {
                continue;
            }
            keys[n] = id;
            n += 1;
            combined = (combined ^ id).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        if n == 1 {
            return 0;
        }
        keys[0] = combined.max(1);
        os_unfair_lock_lock(lock);
        let mut hit = false;
        if mark != 0 {
            let keep = if n == 2 { 2 } else { 1 };
            for key in &keys[..keep] {
                nvn_hm_put(
                    map,
                    ptr::from_ref(key).cast(),
                    ptr::without_provenance_mut(1),
                );
            }
        } else {
            hit = keys[..n]
                .iter()
                .any(|key| !nvn_hm_get(map, ptr::from_ref(key).cast()).is_null());
        }
        os_unfair_lock_unlock(lock);
        i32::from(hit)
    }
}

// Pipeline descriptors supply up to three borrowed functions. The mesh
// stage needs an object function only for some shaders, and the fragment
// function can be absent from any graphics pipeline.
#[derive(Clone, Copy)]
enum Pipeline {
    Render,
    Mesh,
    Compute,
    Other,
}

unsafe fn instance(object: Id, class: &CStr) -> bool {
    unsafe { send!(object, c"isKindOfClass:", Id => objc_getClass(class.as_ptr()); bool) }
}

impl Pipeline {
    unsafe fn classify(descriptor: Id) -> Self {
        unsafe {
            if instance(descriptor, c"MTL4RenderPipelineDescriptor") {
                Self::Render
            } else if instance(descriptor, c"MTL4MeshRenderPipelineDescriptor") {
                Self::Mesh
            } else if instance(descriptor, c"MTL4ComputePipelineDescriptor") {
                Self::Compute
            } else {
                Self::Other
            }
        }
    }

    fn count(self) -> usize {
        match self {
            Self::Render => 2,
            Self::Mesh => 3,
            Self::Compute => 1,
            Self::Other => 0,
        }
    }

    unsafe fn functions(self, descriptor: Id) -> [Id; 3] {
        let nil = null_mut();
        unsafe {
            match self {
                Self::Render => [
                    send!(descriptor, c"vertexFunctionDescriptor"; Id),
                    send!(descriptor, c"fragmentFunctionDescriptor"; Id),
                    nil,
                ],
                Self::Mesh => [
                    send!(descriptor, c"objectFunctionDescriptor"; Id),
                    send!(descriptor, c"meshFunctionDescriptor"; Id),
                    send!(descriptor, c"fragmentFunctionDescriptor"; Id),
                ],
                Self::Compute => [
                    send!(descriptor, c"computeFunctionDescriptor"; Id),
                    nil,
                    nil,
                ],
                Self::Other => [nil; 3],
            }
        }
    }
}

type Test = unsafe extern "C" fn(Id) -> i32;
type Resolve = unsafe extern "C" fn(Id, Id, Id, *mut Id) -> Id;

unsafe extern "C" {
    fn objc_storeStrong(slot: *mut Id, object: Id);
}

unsafe fn prepare(fd: Id, required: bool, keep: *mut Id, resolve: Resolve, died: Test) -> bool {
    use crate::metal_library::Owned;
    if fd.is_null() {
        return !required;
    }
    unsafe {
        let specialized = instance(fd, c"MTL4SpecializedFunctionDescriptor");
        let inner = if specialized {
            send!(fd, c"functionDescriptor"; Id)
        } else {
            fd
        };
        if !instance(inner, c"MTL4LibraryFunctionDescriptor") {
            return !specialized;
        }
        let library = send!(inner, c"library"; Id);
        let name = send!(inner, c"name"; Id);
        if library.is_null() || name.is_null() {
            return false;
        }
        if !specialized {
            let f = Owned(send!(library, c"newFunctionWithName:", Id => name; Id));
            if f.0.is_null() {
                return false;
            }
            objc_storeStrong(keep, f.0);
            return true;
        }
        let mut cv = send!(fd, c"constantValues"; Id);
        let temporary;
        if cv.is_null() {
            temporary =
                Owned(send!(objc_getClass(c"MTLFunctionConstantValues".as_ptr()), c"new"; Id));
            cv = temporary.0;
        }
        let mut error = null_mut();
        let mut f = resolve(library, name, cv, &raw mut error);
        if f.is_null() && died(error) != 0 {
            error = null_mut();
            f = resolve(library, name, cv, &raw mut error);
        }
        if f.is_null() {
            return false;
        }
        objc_storeStrong(keep, f);
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_prepare(
    desc: Id,
    keep: *mut Id,
    resolve: Resolve,
    died: Test,
) -> i32 {
    unsafe {
        let pipeline = Pipeline::classify(desc);
        let f = pipeline.functions(desc);
        let required = usize::from(matches!(pipeline, Pipeline::Mesh));
        i32::from(
            (0..pipeline.count()).all(|i| prepare(f[i], i == required, keep.add(i), resolve, died)),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_fallback(
    desc: Id,
    sparse: Test,
    clear: unsafe extern "C" fn(Id) -> Id,
) -> Id {
    unsafe {
        let pipeline = Pipeline::classify(desc);
        let f = pipeline.functions(desc);
        if !f[..pipeline.count()].iter().any(|&item| sparse(item) != 0) {
            return null_mut();
        }
        let copy = objc_autorelease(send!(desc, c"copy"; Id));
        match pipeline {
            Pipeline::Render => {
                send!(copy, c"setVertexFunctionDescriptor:", Id => clear(f[0]); ());
                send!(copy, c"setFragmentFunctionDescriptor:", Id => clear(f[1]); ());
            }
            Pipeline::Mesh => {
                send!(copy, c"setObjectFunctionDescriptor:", Id => clear(f[0]); ());
                send!(copy, c"setMeshFunctionDescriptor:", Id => clear(f[1]); ());
                send!(copy, c"setFragmentFunctionDescriptor:", Id => clear(f[2]); ());
            }
            Pipeline::Compute => {
                send!(copy, c"setComputeFunctionDescriptor:", Id => clear(f[0]); ())
            }
            Pipeline::Other => {}
        }
        copy
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_ids(
    desc: Id,
    out: *mut u64,
    identify: unsafe extern "C" fn(Id) -> u64,
) -> i32 {
    unsafe {
        let pipeline = Pipeline::classify(desc);
        let mut n = 0;
        // The compile guard claims only functions before the rasterizer.
        // Shared pixel functions can be compiled by concurrent workers.
        let count = match pipeline {
            Pipeline::Mesh => 2,
            Pipeline::Render | Pipeline::Compute => 1,
            Pipeline::Other => 0,
        };
        let functions = pipeline.functions(desc);
        for (i, function) in functions.into_iter().enumerate() {
            let id = if i < count { identify(function) } else { 0 };
            out.add(n).write(id);
            n += usize::from(id != 0);
        }
        n as i32
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_sparse_desc(
    desc: Id,
    mark: i32,
    probe: unsafe extern "C" fn(Id, Id, Id) -> i32,
    update: unsafe extern "C" fn(Id, Id, Id),
) -> i32 {
    unsafe {
        let [a, b, c] = Pipeline::classify(desc).functions(desc);
        if mark == 0 {
            probe(a, b, c)
        } else {
            update(a, b, c);
            0
        }
    }
}

const _: () = {
    assert!(size_of::<Slot>() == 16);
    assert!(size_of::<Seen>() == 32);
    assert!(size_of::<Tables>() == 32);
    assert!(size_of::<Range>() == 16);
};
