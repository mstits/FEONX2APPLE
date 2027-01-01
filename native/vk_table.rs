// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan shader metadata shared by the offline table, runtime compilation
//! and command replay. Keys and shader names are byte strings. The host
//! appends during initialization, then publishes an immutable, sorted table.
//! Teardown frees each resource array and the table with libc free().
use core::{
    ffi::{CStr, c_char, c_void},
    mem::{self, offset_of},
    ptr, slice,
};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ShaderResource {
    pub(crate) kind: u8,
    pub(crate) set: u8,
    pub(crate) slot: u8,
    pub(crate) count: u16,
    pub(crate) binding: u16,
    pub(crate) arg_id: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct TessLayout {
    pub(crate) stride: u32,
    pub(crate) signature: [u8; 17],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct GeometryLayout {
    pub(crate) stride: u32,
    pub(crate) pos_desc: u32,
    pub(crate) loc_desc: [u32; 32],
}

#[repr(C)]
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ShaderInfo {
    pub(crate) key: [u8; 17],
    pub(crate) entry: [u8; 17],
    pub(crate) metal: [u8; 52],
    pub(crate) frag: i32,
    pub(crate) comp: i32,
    pub(crate) nres: i32,
    pub(crate) geom_vp: i32,
    pub(crate) wg: [u16; 3],
    pub(crate) res: *mut ShaderResource,
    pub(crate) tess_domain: u32,
    pub(crate) tess_points: u32,
    pub(crate) tess_partition: u32,
    pub(crate) tess_winding: u32,
    pub(crate) tess_input: TessLayout,
    pub(crate) tess_control: TessLayout,
    pub(crate) tess_patch: TessLayout,
    pub(crate) geom_in: u8,
    pub(crate) geom_out_prim: u8,
    pub(crate) geom_inv: u8,
    pub(crate) geom_max_v: u16,
    pub(crate) geom_max_p: u16,
    pub(crate) geom_vtx: GeometryLayout,
}

impl Default for ShaderInfo {
    fn default() -> Self {
        // The C ABI contains only integer fields, arrays and a nullable pointer.
        unsafe { mem::zeroed() }
    }
}

const _: () = {
    assert!(size_of::<ShaderResource>() == 10 && offset_of!(ShaderResource, count) == 4);
    assert!(size_of::<TessLayout>() == 24 && size_of::<GeometryLayout>() == 136);
    assert!(size_of::<ShaderInfo>() == 352 && offset_of!(ShaderInfo, frag) == 88);
    assert!(offset_of!(ShaderInfo, res) == 112 && offset_of!(ShaderInfo, tess_input) == 136);
    assert!(offset_of!(ShaderInfo, geom_vtx) == 216);
};

type File = *mut c_void;
type Text = *const c_char;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn getline(line: *mut *mut c_char, capacity: *mut usize, file: File) -> isize;
    fn ferror(file: File) -> i32;
    fn fclose(file: File) -> i32;
    fn qsort(
        base: *mut c_void,
        count: usize,
        size: usize,
        cmp: unsafe extern "C" fn(*const c_void, *const c_void) -> i32,
    );
    fn feo_vk_table_open(
        dir: Text,
        path: *mut c_char,
        capacity: usize,
        buffer: *mut *mut c_void,
        trailer: *mut i32,
    ) -> File;
}

#[cold]
fn fatal(message: &CStr) -> ! {
    unsafe { dm_log(c"[dm] FATAL [vk] %s".as_ptr(), message.as_ptr()) };
    std::process::abort();
}

// Decimal fields require a digit at the cursor. Reject a sign, whitespace
// or overflow instead of accepting a truncated number.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn consume(&mut self, prefix: &[u8]) -> bool {
        if let Some(rest) = self.0.strip_prefix(prefix) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, prefix: &[u8]) -> Option<()> {
        self.consume(prefix).then_some(())
    }

    fn number(&mut self) -> Option<u32> {
        let mut value = 0u32;
        let start = self.0.len();
        while let [digit @ b'0'..=b'9', rest @ ..] = self.0 {
            value = value
                .checked_mul(10)?
                .checked_add(u32::from(digit - b'0'))?;
            self.0 = rest;
        }
        (self.0.len() < start).then_some(value)
    }

    fn short(&mut self) -> Option<u16> {
        u16::try_from(self.number()?).ok()
    }

    fn mode(&mut self, max: u32) -> Option<u32> {
        let value = self.number()?;
        self.expect(b",")?;
        (1..=max).contains(&value).then_some(value)
    }

    fn tess_layout(&mut self) -> Option<TessLayout> {
        let stride = u32::from(self.short()?);
        self.expect(b",")?;
        let (hex, rest) = self.0.split_first_chunk::<16>()?;
        if !hex.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        let mut signature = [0; 17];
        signature[..16].copy_from_slice(hex);
        self.0 = rest;
        // The legacy parser also accepts a comma after the final layout.
        if !matches!(self.0, [] | [b';', ..]) {
            self.expect(b",")?;
        }
        Some(TessLayout { stride, signature })
    }

    fn geometry(&mut self, layout: &mut GeometryLayout) -> Option<()> {
        layout.stride = self.number()?;
        if layout.stride == 0 || !layout.stride.is_multiple_of(4) {
            return None;
        }
        self.expect(b",")?;
        layout.pos_desc = self.number()?;
        while self.consume(b",") {
            let index = usize::from(self.short()?);
            self.expect(b"=")?;
            *layout.loc_desc.get_mut(index)? = self.number()?;
        }
        Some(())
    }
}

fn stage(text: &[u8], info: &mut ShaderInfo) -> Option<()> {
    let mut fields = Fields(text);
    if text == b"vert" {
        return Some(());
    }
    if text == b"frag" {
        info.frag = 1;
        return Some(());
    }
    if fields.consume(b"comp:") {
        info.comp = 1;
        for (i, dimension) in info.wg.iter_mut().enumerate() {
            if i != 0 {
                fields.expect(b",")?;
            }
            *dimension = fields.short()?;
            if *dimension == 0 {
                return None;
            }
        }
    } else if fields.consume(b"geomvp:") {
        let location = fields.short()?;
        if location >= 32 {
            return None;
        }
        info.geom_vp = i32::from(location) + 1;
    } else if fields.consume(b"geom:") {
        info.geom_in = fields.mode(3)? as u8;
        info.geom_out_prim = fields.mode(3)? as u8;
        info.geom_max_v = fields.mode(256)? as u16;
        info.geom_max_p = fields.mode(256)? as u16;
        info.geom_inv = u8::try_from(fields.short()?).ok()?;
        if info.geom_inv == 0 {
            return None;
        }
    } else if fields.consume(b"vert:g:") {
        fields.geometry(&mut info.geom_vtx)?;
    } else if fields.consume(b"vert:") {
        info.tess_input = fields.tess_layout()?;
        if info.tess_input.stride == 0 {
            return None;
        }
        if fields.consume(b";g:") {
            fields.geometry(&mut info.geom_vtx)?;
        }
    } else {
        let control = fields.consume(b"tesc:");
        if control {
            info.tess_points = fields.mode(32)?;
        } else {
            fields.expect(b"tese:")?;
        }
        info.tess_domain = fields.mode(4)?;
        if info.tess_domain < 3 {
            return None;
        }
        if control {
            info.tess_partition = fields.mode(3)?;
            info.tess_winding = fields.mode(2)?;
            info.tess_input = fields.tess_layout()?;
            if info.tess_input.stride == 0 {
                return None;
            }
        }
        info.tess_control = fields.tess_layout()?;
        info.tess_patch = fields.tess_layout()?;
    }
    fields.0.is_empty().then_some(())
}

fn resource(token: &[u8]) -> Option<ShaderResource> {
    let (&kind, rest) = token.split_first()?;
    let argument = matches!(kind, b'U' | b'B' | b'T' | b'S');
    let limit = match kind {
        b'o' => 32,
        b's' | b'c' => 16,
        b'u' | b'b' | b't' | b'p' | b'q' | b'U' | b'B' | b'T' | b'S' => 31,
        _ => return None,
    };
    let mut fields = Fields(rest);
    fields.expect(b":")?;
    let set = fields.short()?;
    fields.expect(b".")?;
    let binding = fields.short()?;
    fields.expect(b"=")?;
    let slot = fields.short()?;
    let count = if fields.consume(b"*") {
        fields.short()?
    } else {
        1
    };
    // Older argument buffers used the SPIR-V binding as the Metal ID.
    let arg_id = if argument && fields.consume(b"@") {
        fields.short()?
    } else {
        binding
    };
    if !fields.0.is_empty()
        || set >= 8
        || binding >= 128
        || slot >= limit
        || !(1..=4096).contains(&count)
        || (!argument && count > limit - slot)
        || (matches!(kind, b'p' | b'o' | b'q') && count != 1)
    {
        return None;
    }
    Some(ShaderResource {
        kind,
        set: set as u8,
        slot: slot as u8,
        count,
        binding,
        arg_id,
    })
}

fn separator(b: &u8) -> bool {
    matches!(b, b' ' | b'\r')
}

// The loader also exposes this parser to callers with a mutable resource
// column. Preserve strtok_r's token boundaries, including on invalid input.
fn resources(mut column: &mut [u8]) -> Result<(*mut ShaderResource, i32), &[u8]> {
    let count = column.split(separator).filter(|s| !s.is_empty()).count();
    if count == 0 {
        return Ok((ptr::null_mut(), 0));
    }
    if count > i32::MAX as usize {
        fatal(c"shader resource table is too large");
    }
    let entries = unsafe { calloc(count, size_of::<ShaderResource>()).cast::<ShaderResource>() };
    if entries.is_null() {
        fatal(c"out of memory for shader resources");
    }
    // Each maximal non-empty token contributes exactly one slot.
    let slots = unsafe { slice::from_raw_parts_mut(entries, count) };
    for entry in slots {
        while column.first().is_some_and(separator) {
            column = &mut column[1..];
        }
        let end = column.iter().position(separator).unwrap_or(column.len());
        let (token, tail) = column.split_at_mut(end);
        if let Some((delimiter, rest)) = tail.split_first_mut() {
            *delimiter = 0;
            column = rest;
        } else {
            column = &mut [];
        }
        let Some(parsed) = resource(token) else {
            unsafe { free(entries.cast()) };
            return Err(token);
        };
        *entry = parsed;
    }
    Ok((entries, count as i32))
}

#[cold]
unsafe fn invalid(key: Text, field: &CStr, token: &[u8]) {
    unsafe {
        dm_log(
            c"[dm] [vk] [RED] shader table %s: invalid %s %.*s; shader refused".as_ptr(),
            key,
            field.as_ptr(),
            i32::try_from(token.len()).unwrap_or(i32::MAX),
            token.as_ptr().cast::<c_char>(),
        );
    }
}

// Only the key is needed from an existing record. On failure no prefix
// of the resource list remains published.
unsafe fn read_resources(info: *mut ShaderInfo, column: &mut [u8]) -> bool {
    let entries = resources(column);
    let valid = entries.is_ok();
    let (data, count) = entries.unwrap_or_else(|token| {
        unsafe { invalid((&raw const (*info).key).cast(), c"resource", token) };
        (ptr::null_mut(), 0)
    });
    unsafe {
        (*info).res = data;
        (*info).nres = count;
    }
    valid
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sh_read_resources(info: *mut ShaderInfo, column: *mut c_char) -> i32 {
    let input = if column.is_null() {
        &mut []
    } else {
        let len = unsafe { CStr::from_ptr(column).to_bytes().len() };
        unsafe { slice::from_raw_parts_mut(column.cast(), len) }
    };
    i32::from(unsafe { read_resources(info, input) })
}

fn parse_row(row: &mut [u8], info: &mut ShaderInfo) -> bool {
    // Keep empty fields. A missing third column is malformed, but a present
    // and empty resource column describes a shader with no bindings.
    let mut columns = row.split_mut(|&b| b == b'\t');
    let key = columns.next().filter(|bytes| bytes.len() == 16);
    let (Some(key), Some(kind), Some(bindings)) = (key, columns.next(), columns.next()) else {
        unsafe { dm_log(c"[dm] [vk] [RED] malformed shader table row; shader refused".as_ptr()) };
        return false;
    };
    info.key[..16].copy_from_slice(key);
    if stage(kind, info).is_none() {
        unsafe { invalid(info.key.as_ptr().cast(), c"stage", kind) };
        return false;
    }
    columns.next(); // optional source path
    if let (Some(entry), Some(metal)) = (columns.next(), columns.next())
        && entry.len() == 16
        && (1..info.metal.len()).contains(&metal.len())
    {
        info.entry[..16].copy_from_slice(entry);
        info.metal[..metal.len()].copy_from_slice(metal);
    }
    unsafe { read_resources(info, bindings) }
}

#[inline]
unsafe fn sort_key<T>(p: *const T) -> u128 {
    // The first 16 bytes of either a module key or a ShaderInfo are the
    // lookup key. Big-endian order matches memcmp without integer alignment.
    u128::from_be_bytes(unsafe { p.cast::<[u8; 16]>().read() })
}

// Use Darwin's existing sort for the same relative placement of equal keys
// when a module contributes multiple entries.
unsafe extern "C" fn compare(a: *const c_void, b: *const c_void) -> i32 {
    unsafe { sort_key(a).cmp(&sort_key(b)) as i32 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_table_read(file: File, out: *mut *mut ShaderInfo, len: *mut i32) {
    let mut rows = unsafe { *out };
    let mut count = unsafe { *len } as usize;
    let mut capacity = count;
    let mut line = ptr::null_mut();
    let mut size = 0;
    loop {
        let n = unsafe { getline(&mut line, &mut size, file) };
        if n < 0 {
            break;
        }
        // getline includes the line break in its byte count. A final bare
        // carriage return is part of the field, unlike a CRLF terminator.
        let mut row = unsafe { slice::from_raw_parts_mut(line.cast::<u8>(), n as usize) };
        if let [body @ .., b'\n'] = row {
            row = if let [rest @ .., b'\r'] = body {
                rest
            } else {
                body
            };
        }
        if row.is_empty() || row[0] == b'#' {
            continue;
        }
        if let Some(end) = row.iter().position(|&b| b == 0) {
            row = &mut row[..end];
        }
        let mut info = ShaderInfo::default();
        if !parse_row(row, &mut info) {
            continue;
        }
        if count == capacity {
            capacity = if capacity == 0 {
                128
            } else {
                (capacity * 2).min(i32::MAX as usize)
            };
            if capacity == count {
                fatal(c"shader table is too large");
            }
            rows = unsafe { realloc(rows.cast(), capacity * size_of::<ShaderInfo>()).cast() };
            if rows.is_null() {
                fatal(c"out of memory for the shader table");
            }
        }
        unsafe { rows.add(count).write(info) };
        count += 1;
    }
    unsafe {
        free(line.cast());
        if ferror(file) != 0 {
            fatal(c"cannot read the shader table");
        }
        if count > 1 {
            qsort(rows.cast(), count, size_of::<ShaderInfo>(), compare);
        }
        out.write(rows);
        len.write(count as i32);
    }
}

// Match the midpoint selected by Darwin bsearch, including duplicate keys.
// The caller supplies exactly 16 readable key bytes, not necessarily a NUL.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_table_find(
    rows: *const ShaderInfo,
    len: i32,
    key: Text,
) -> *const ShaderInfo {
    let key = unsafe { sort_key(key) };
    let mut low = 0;
    let mut high = len as usize;
    while low < high {
        let mid = low + (high - low) / 2;
        let row = unsafe { rows.add(mid) };
        let candidate = unsafe { sort_key(row) };
        if key == candidate {
            return row;
        }
        if key < candidate {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    ptr::null()
}

// The same FILE abstraction serves disk tables and memory-backed trailers.
// Only the trailer case transfers a backing allocation, live until fclose.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_table_load(
    dir: Text,
    path: *mut c_char,
    capacity: usize,
    out: *mut *mut ShaderInfo,
    len: *mut i32,
) -> i32 {
    let mut buffer = ptr::null_mut();
    let mut trailer = 0;
    unsafe {
        let file = feo_vk_table_open(dir, path, capacity, &mut buffer, &mut trailer);
        if file.is_null() {
            if !dir.is_null() && *dir != 0 {
                dm_log(
                    c"[dm] [vk] [RED] cannot open %s (run dm/gfx/tools/vk_shaders.py first)"
                        .as_ptr(),
                    path,
                );
            } else if trailer != 0 {
                dm_log(
                    c"[dm] [vk] [RED] cannot read the shader table of the RomFS trailer".as_ptr(),
                );
            } else {
                dm_log(c"[dm] [vk] [RED] DM_MSL_DIR not set and DM_ROMFS has no vk/vk_shaders.tsv trailer".as_ptr());
            }
            return 0;
        }
        feo_vk_table_read(file, out, len);
        fclose(file);
        free(buffer);
    }
    1
}
