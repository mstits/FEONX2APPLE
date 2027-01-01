// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Compact shader library index. The renderer builds it once before concurrent
//! lookups, then frees both C allocations when the renderer is torn down.
//! Dictionary fallback and NSString creation stay on the Objective-C stack.

use core::{
    ffi::{c_char, c_void},
    ptr, slice,
};

unsafe extern "C" {
    fn malloc(n: usize) -> *mut c_void;
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn strncmp(a: *const c_char, b: *const c_char, count: usize) -> i32;
    fn memchr(s: *const c_void, c: i32, n: usize) -> *mut c_void;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    hash: u64,
    offset: u32,
    stage: u8,
    library: u8,
}

#[repr(C)]
struct Table {
    entries: *mut Entry,
    capacity: usize,
    count: usize,
    arena: *mut u8,
    used: usize,
    reserved: usize,
}

#[repr(C)]
struct Cursor {
    next: usize,
    added: usize,
    name: *const u8,
    name_len: usize,
    stage: *const u8,
    stage_len: usize,
    id: u8,
    deferred: u8,
    upscale: u8,
}

const _: () = {
    assert!(size_of::<Entry>() == 16);
    assert!(size_of::<Table>() == 48);
    assert!(size_of::<Cursor>() == 56);
};

fn stage_id(stage: &[u8]) -> u8 {
    match stage {
        b"vertex" => 1,
        b"pixel" => 2,
        b"compute" => 3,
        b"geometry" => 4,
        b"tess_control" => 5,
        b"tess_evaluation" => 6,
        b"task" => 7,
        b"mesh" => 8,
        _ => 0,
    }
}

// Retain the renderer's probe sequence and first-insertion order across
// growth. Offset zero denotes an empty bucket, including after teardown.
#[inline]
fn bytes_hash(name: &[u8], dedicated: bool) -> u64 {
    #[inline(always)]
    fn add(h: u64, b: u8) -> u64 {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    }
    let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ u64::from(dedicated);
    let (blocks, tail) = name.as_chunks::<8>();
    for block in blocks {
        for &b in block {
            h = add(h, b);
        }
    }
    tail.iter().copied().fold(h, add).max(1)
}

// Shader identifiers often fill several full 16-byte lanes. Compare these
// directly and retain strncmp's embedded-NUL behavior on a mismatch.
#[inline]
fn same_name(existing: &[u8], name: &[u8]) -> bool {
    let (a, x) = existing.as_chunks::<16>();
    let (b, y) = name.as_chunks::<16>();
    let same = a.iter().zip(b).all(|(left, right)| left == right)
        && x.iter().zip(y).all(|(left, right)| left == right);
    same || unsafe { strncmp(existing.as_ptr().cast(), name.as_ptr().cast(), name.len()) == 0 }
}

// Both indexes use the same open addressing and reserve zero for empty
// buckets. A failed optional cache allocation leaves the old table intact.
// SAFETY: entries holds capacity initialized, C-allocated values. T must be
// valid when zeroed. Callers have exclusive access throughout rehashing.
#[cold]
unsafe fn grow<T: Copy>(
    entries: &mut *mut T,
    capacity: &mut usize,
    initial: usize,
    hash: impl Fn(&T) -> u64,
) -> bool {
    let next = if *capacity == 0 {
        initial
    } else {
        *capacity * 2
    };
    let storage = unsafe { calloc(next, size_of::<T>()).cast::<T>() };
    if storage.is_null() {
        return false;
    }
    for i in 0..*capacity {
        let entry = unsafe { &*entries.add(i) };
        let h = hash(entry);
        if h == 0 {
            continue;
        }
        let mut slot = h as usize & (next - 1);
        unsafe {
            while hash(&*storage.add(slot)) != 0 {
                slot = (slot + 1) & (next - 1);
            }
            storage.add(slot).write(*entry);
        }
    }
    unsafe { free(entries.cast()) };
    *entries = storage;
    *capacity = next;
    true
}

impl Table {
    fn append(&mut self, name: &[u8]) -> Option<u32> {
        if self.arena.is_null() {
            self.reserved = 1 << 20;
            self.arena = unsafe { malloc(self.reserved).cast() };
            self.used = 1;
            if self.arena.is_null() {
                return None;
            }
            unsafe { self.arena.write(0) };
        }
        let offset = u32::try_from(self.used).ok()?;
        let need = self.used.checked_add(name.len())?.checked_add(1)?;
        if need > self.reserved {
            let reserved = need.checked_next_power_of_two()?;
            let arena = unsafe { realloc(self.arena.cast(), reserved).cast::<u8>() };
            if arena.is_null() {
                return None;
            }
            self.arena = arena;
            self.reserved = reserved;
        }
        unsafe {
            ptr::copy_nonoverlapping(name.as_ptr(), self.arena.add(self.used), name.len());
            self.arena.add(need - 1).write(0);
        }
        self.used = need;
        Some(offset)
    }

    // Returns the matching bucket or the first vacant one. Inserts grow
    // before reaching half capacity, so all probe chains terminate.
    #[inline]
    fn probe(&self, name: &[u8], hash: u64) -> usize {
        let mask = self.capacity - 1;
        let mut slot = hash as usize & mask;
        loop {
            let entry = unsafe { &*self.entries.add(slot) };
            if entry.offset == 0 {
                return slot;
            }
            if entry.hash == hash && name.len() < self.used - entry.offset as usize {
                let existing = unsafe { self.arena.add(entry.offset as usize) };
                if unsafe {
                    *existing.add(name.len()) == 0
                        && same_name(slice::from_raw_parts(existing, name.len()), name)
                } {
                    return slot;
                }
            }
            slot = (slot + 1) & mask;
        }
    }

    fn find(&self, name: &[u8]) -> Option<&Entry> {
        if self.capacity == 0 || self.arena.is_null() || name.is_empty() {
            return None;
        }
        let slot = self.probe(name, bytes_hash(name, false));
        let entry = unsafe { &*self.entries.add(slot) };
        (entry.offset != 0).then_some(entry)
    }

    fn insert(&mut self, name: &[u8], stage: u8, library: u8) -> bool {
        if name.is_empty() || stage == 0 {
            return false;
        }
        let hash = bytes_hash(name, false);
        if (self.count + 1) * 2 >= self.capacity {
            // The sibling loader skips existing names before resizing.
            if library != 0 && self.capacity != 0 {
                let slot = self.probe(name, hash);
                if unsafe { (*self.entries.add(slot)).offset } != 0 {
                    return false;
                }
            }
            if !unsafe { grow(&mut self.entries, &mut self.capacity, 65536, |e| e.hash) } {
                return false;
            }
        }
        let slot = unsafe { self.entries.add(self.probe(name, hash)) };
        if unsafe { (*slot).offset } != 0 {
            // A primary row can update the stage, but keeps the library
            // that originally introduced this name.
            if library != 0 {
                return false;
            }
            unsafe { (*slot).stage = stage };
            return true;
        }
        let Some(offset) = self.append(name) else {
            return false;
        };
        unsafe {
            slot.write(Entry {
                hash,
                offset,
                stage,
                library,
            })
        };
        self.count += 1;
        true
    }
}

#[inline]
fn split(bytes: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let p = unsafe { memchr(bytes.as_ptr().cast(), i32::from(delimiter), bytes.len()) };
    if p.is_null() {
        return None;
    }
    let len = unsafe { p.cast::<u8>().offset_from_unsigned(bytes.as_ptr()) };
    Some((&bytes[..len], &bytes[len + 1..]))
}

struct Row<'a> {
    stage: &'a [u8],
    name: &'a [u8],
    notes: &'a [u8],
}

impl<'a> Row<'a> {
    fn parse(line: &'a [u8]) -> Option<Self> {
        if line.is_empty() || line[0] == b'#' || line.starts_with(b"package") {
            return None;
        }
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let (_, rest) = split(line, b'\t')?;
        let (_, rest) = split(rest, b'\t')?;
        let (stage, rest) = split(rest, b'\t')?;
        let (name, notes) = split(rest, b'\t').unwrap_or((rest, &[]));
        Some(Self { stage, name, notes })
    }

    fn upscale(&self) -> bool {
        let notes = split(self.notes, b'\t').map_or(self.notes, |(first, _)| first);
        notes.windows(8).any(|s| s == b"#NDSR@0x")
    }
}

// SAFETY: replay owns a zero-initialized table and a cursor for the whole
// parse. Name/stage views refer to the caller's live byte buffer. No table
// reference survives a call, including the yields to Objective-C below.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shmap_parse(
    table: &mut Table,
    buf: *const u8,
    len: usize,
    library: u8,
    check_dictionary: i32,
    cursor: &mut Cursor,
) -> i32 {
    if buf.is_null() || cursor.next >= len {
        return 0;
    }
    let text = unsafe { slice::from_raw_parts(buf, len) };
    let mut bytes = &text[cursor.next..];
    while !bytes.is_empty() {
        let (line, rest) = split(bytes, b'\n').unwrap_or((bytes, &[]));
        bytes = rest;
        let Some(row) = Row::parse(line) else {
            continue;
        };
        let id = stage_id(row.stage);
        let deferred = id != 0 && library != 0 && check_dictionary != 0;
        let upscale = id == 3 && row.upscale();
        if deferred {
            if table.find(row.name).is_some() {
                continue;
            }
        } else if id != 0 {
            if !table.insert(row.name, id, library) {
                continue;
            }
            cursor.added += 1;
            if !upscale {
                continue;
            }
        }
        // Only unknown stages, dictionary conflicts, and tagged compute
        // entries need Foundation. Never unwind an Objective-C call via Rust.
        cursor.next = len - bytes.len();
        cursor.name = row.name.as_ptr();
        cursor.name_len = row.name.len();
        cursor.stage = row.stage.as_ptr();
        cursor.stage_len = row.stage.len();
        cursor.id = id;
        cursor.deferred = u8::from(deferred);
        cursor.upscale = u8::from(upscale);
        return 1;
    }
    cursor.next = len;
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shmap_insert(table: &mut Table, cursor: &Cursor, library: u8) -> i32 {
    let name = unsafe { slice::from_raw_parts(cursor.name, cursor.name_len) };
    i32::from(table.insert(name, cursor.id, library))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shmap_find(table: &Table, name: *const u8, len: usize) -> *const Entry {
    if name.is_null() || len == 0 {
        return ptr::null();
    }
    table
        .find(unsafe { slice::from_raw_parts(name, len) })
        .map_or(ptr::null(), ptr::from_ref)
}

// The renderer serializes lazy constant-bank materialization with g_c1_lock.
// Shared banks are retained and their assigned slices stay immutable through
// teardown. Cache the slice address as well as the unretained buffer identity
// so comparing constants never needs to message an Objective-C object.
#[derive(Clone, Copy)]
#[repr(C)]
struct Constant {
    hash: u64,
    buffer: *mut c_void,
    gpu: u64,
    offset: usize,
    len: u16,
    dedicated: u8,
    bytes: *const u8,
}

#[repr(C)]
struct Constants {
    entries: *mut Constant,
    capacity: usize,
    count: usize,
}
const _: () = {
    assert!(size_of::<Constants>() == 24);
    assert!(size_of::<Constant>() == 48);
    assert!(core::mem::offset_of!(Constant, bytes) == 40);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_c1_zero(bytes: *const u8, len: usize) -> i32 {
    let data = unsafe { slice::from_raw_parts(bytes, len) };
    let (lines, tail) = data.as_chunks::<128>();
    i32::from(lines.iter().all(|line| line == &[0; 128]) && tail.iter().all(|&b| b == 0))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_c1_find(
    table: &Constants,
    bytes: *const u8,
    len: usize,
    dedicated: i32,
    hash_out: *mut u64,
) -> *const Constant {
    let data = unsafe { slice::from_raw_parts(bytes, len) };
    let hash = bytes_hash(data, dedicated != 0);
    unsafe { hash_out.write(hash) };
    if table.capacity != 0 {
        let mask = table.capacity - 1;
        let mut i = hash as usize & mask;
        loop {
            let e = unsafe { &*table.entries.add(i) };
            if e.hash == 0 {
                break;
            }
            if e.hash == hash
                && usize::from(e.len) == len
                && e.dedicated == dedicated as u8
                && unsafe { slice::from_raw_parts(e.bytes, len) } == data
            {
                return e;
            }
            i = (i + 1) & mask;
        }
    }
    ptr::null()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_c1_put(table: &mut Constants, entry: &Constant) {
    if (table.count + 1) * 2 >= table.capacity
        && !unsafe { grow(&mut table.entries, &mut table.capacity, 1024, |e| e.hash) }
    {
        return;
    }
    let mask = table.capacity - 1;
    let mut i = entry.hash as usize & mask;
    unsafe {
        while (*table.entries.add(i)).hash != 0 {
            i = (i + 1) & mask;
        }
        table.entries.add(i).write(*entry);
    }
    table.count += 1;
}
