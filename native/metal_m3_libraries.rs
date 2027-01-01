// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN shader routing, constant banks and Metal library loading. Global
//! storage is shared with the renderer. An Objective-C object passed here
//! is borrowed unless a method beginning with new/alloc creates it.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use core::{
    ffi::{CStr, c_char},
    ptr::{self, null_mut},
};

unsafe extern "C" {
    fn objc_retain(object: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, value: Id);
    fn feo_shmap_parse(
        table: Id,
        input: *const u8,
        len: usize,
        library: u8,
        check_dictionary: i32,
        cursor: *mut Cursor,
    ) -> i32;
    fn feo_shmap_insert(table: Id, row: *const Cursor, library: u8) -> i32;
    fn feo_shmap_find(table: Id, key: *const u8, len: usize) -> *const Entry;
    fn feo_c1_zero(bytes: *const u8, len: usize) -> i32;
    fn feo_c1_find(
        cache: Id,
        bytes: *const u8,
        len: usize,
        dedicated: i32,
        hash: *mut u64,
    ) -> *const Constant;
    fn feo_c1_put(cache: Id, entry: *const Constant);
}

const UTF8: usize = 4;
#[repr(C)]
struct Entry {
    hash: u64,
    offset: u32,
    stage: u8,
    library: u8,
}
#[repr(C)]
#[derive(Default)]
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
    assert!(size_of::<Cursor>() == 56);
    assert!(core::mem::offset_of!(Cursor, upscale) == 50);
};

#[repr(C)]
struct Index {
    table: Id,
    stages: *mut Id,
    owner: *mut Id,
    libraries: *mut Id,
    upscale: *mut Id,
    siblings: *mut Id,
}

unsafe fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}

unsafe fn decode(bytes: *const u8, len: usize) -> Owned {
    unsafe {
        let s = send!(class(c"NSString"), c"alloc"; Id);
        Owned(
            send!(s, c"initWithBytes:length:encoding:", *const u8 => bytes, usize => len, usize => UTF8; Id),
        )
    }
}

unsafe fn ensure(slot: *mut Id, kind: &CStr) -> Id {
    unsafe {
        if (*slot).is_null() {
            let new = Owned(send!(class(kind), c"new"; Id));
            objc_storeStrong(slot, new.0);
        }
        *slot
    }
}

// These three messages run for every shader lookup, including cache hits.
// Keep the selector token once per call site, as Clang does for literal
// selectors. The runtime owns selector strings for the process lifetime.
macro_rules! cached_send {
    ($target:expr, $selector:literal $(, $ty:ty => $arg:expr)* ; $result:ty) => {{
        static SELECTOR: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let selector = *SELECTOR.get_or_init(|| sel_registerName($selector.as_ptr()) as usize);
        let invoke: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($target, selector as Id $(, $arg)*)
    }};
}

unsafe fn lookup(dictionary: Id, key: Id) -> Id {
    unsafe { cached_send!(dictionary, c"objectForKeyedSubscript:", Id => key; Id) }
}

unsafe fn put(slot: *mut Id, key: Id, value: Id) {
    unsafe {
        let dictionary = ensure(slot, c"NSMutableDictionary");
        send!(dictionary, c"setObject:forKeyedSubscript:", Id => value, Id => key; ());
    }
}

unsafe fn count(collection: Id) -> usize {
    unsafe { cached_send!(collection, c"count"; usize) }
}

unsafe fn utf8(s: Id) -> *const c_char {
    unsafe { cached_send!(s, c"UTF8String"; *const c_char) }
}

impl Index {
    // Some clients replace the dictionary at runtime. Only its original
    // identity has entries in the compact index.
    unsafe fn owns_table(&self) -> bool {
        unsafe { !(*self.stages).is_null() && *self.stages == *self.owner }
    }

    unsafe fn entry(&self, name: Id, try_base: bool) -> Option<&Entry> {
        unsafe {
            let p = utf8(name);
            if p.is_null() {
                return None;
            }
            let bytes = CStr::from_ptr(p).to_bytes();
            let mut entry = feo_shmap_find(self.table, bytes.as_ptr(), bytes.len());
            if entry.is_null()
                && try_base
                && let Some(at) = bytes.iter().position(|&b| b == b'_')
            {
                entry = feo_shmap_find(self.table, bytes.as_ptr(), at);
            }
            entry.as_ref()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_stage(index: &Index, name: Id) -> Id {
    const STAGES: [&CStr; 8] = [
        c"vertex",
        c"pixel",
        c"compute",
        c"geometry",
        c"tess_control",
        c"tess_evaluation",
        c"task",
        c"mesh",
    ];
    if name.is_null() {
        return null_mut();
    }
    unsafe {
        let found = lookup(*index.stages, name);
        if !found.is_null() || !index.owns_table() {
            return found;
        }
        // The original stage names were immortal NSString literals. Hold a
        // single immutable instance per stage instead of autoreleasing one
        // object for every shader requested by every prewarm worker.
        static NAMES: [std::sync::OnceLock<usize>; 8] = [const { std::sync::OnceLock::new() }; 8];
        let Some(entry) = index.entry(name, false) else {
            return null_mut();
        };
        let i = entry.stage.wrapping_sub(1) as usize;
        STAGES.get(i).map_or(null_mut(), |stage| {
            *NAMES[i].get_or_init(|| objc_retain(string(stage)) as usize) as Id
        })
    }
}

#[repr(C)]
struct Range {
    start: usize,
    length: usize,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_library(index: &Index, name: Id) -> u8 {
    if name.is_null() {
        return 0;
    }
    unsafe {
        let library = *index.libraries;
        if !library.is_null() {
            let mut id = lookup(library, name);
            if id.is_null() {
                let at = send!(name, c"rangeOfString:", Id => string(c"_"); Range).start;
                if at != isize::MAX as usize {
                    id = lookup(library, send!(name, c"substringToIndex:", usize => at; Id));
                }
            }
            if !id.is_null() {
                return send!(id, c"unsignedIntValue"; u32) as u8;
            }
        }
        if index.owns_table() && count(*index.siblings) != 0 {
            return index.entry(name, true).map_or(0, |e| e.library);
        }
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_index(
    index: &Index,
    input: *const u8,
    len: usize,
    library: u8,
) -> usize {
    let mut row = Cursor::default();
    unsafe {
        let mut deferred = i32::from(library != 0 && count(*index.stages) != 0);
        loop {
            if feo_shmap_parse(index.table, input, len, library, deferred, &mut row) == 0 {
                return row.added;
            }
            let key = decode(row.name, row.name_len);
            if row.id == 0 {
                let stage = decode(row.stage, row.stage_len);
                if key.0.is_null()
                    || stage.0.is_null()
                    || (library != 0 && !feo_m3_stage(index, key.0).is_null())
                {
                    continue;
                }
                put(index.stages, key.0, stage.0);
                if library != 0 {
                    let n =
                        send!(class(c"NSNumber"), c"numberWithUnsignedChar:", u8 => library; Id);
                    put(index.libraries, key.0, n);
                    deferred = 1;
                }
                row.added += 1;
                continue;
            }
            if row.deferred != 0 {
                if (!key.0.is_null() && !lookup(*index.stages, key.0).is_null())
                    || feo_shmap_insert(index.table, &row, library) == 0
                {
                    continue;
                }
                row.added += 1;
            }
            if row.upscale != 0 {
                let set = ensure(index.upscale, c"NSMutableSet");
                if !key.0.is_null() {
                    send!(set, c"addObject:", Id => key.0; ());
                }
            }
        }
    }
}

const BANK: usize = 4 << 20;
const DECL: usize = 64 << 10;

#[repr(C)]
struct Banks {
    cache: Id,
    banks: *mut Id,
    offset: *mut usize,
    allocated: *mut usize,
    used: *mut usize,
    count: *mut u64,
    resident: unsafe extern "C" fn(Id),
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Constant {
    hash: u64,
    buffer: Id,
    gpu: u64,
    offset: usize,
    len: u16,
    dedicated: u8,
    bytes: *const u8,
}
const _: () = assert!(size_of::<Constant>() == 48);

impl Banks {
    // A dedicated constant occupies a complete zero-padded 64 KiB slice.
    // Packed constants have a guard after the last slice. A single residency
    // registration covers all 64 or more slices allocated from a bank.
    unsafe fn bank(&self, device: Id, room: usize) -> Id {
        unsafe {
            let banks = ensure(self.banks, c"NSMutableArray");
            if count(banks) == 0 || *self.offset + room > BANK {
                let bank = Owned(
                    send!(device, c"newBufferWithLength:options:", usize => BANK, usize => 0; Id),
                );
                if bank.0.is_null() {
                    return null_mut();
                }
                (self.resident)(bank.0);
                let dst = send!(bank.0, c"contents"; *mut u8);
                dst.write_bytes(0, BANK);
                send!(banks, c"addObject:", Id => bank.0; ());
                *self.offset = 0;
                *self.allocated += BANK;
            }
            send!(banks, c"lastObject"; Id)
        }
    }
}

// The caller holds g_c1_lock from the lazy-materialization check through
// releasing the source bytes. The cache borrows immutable bank slices.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_constants(
    banks: &Banks,
    device: Id,
    src: *const u8,
    len: usize,
    name: *const c_char,
    force: i32,
    guard: Id,
    output: *mut Id,
    gpu: *mut u64,
    offset: *mut usize,
) -> i32 {
    unsafe {
        if src.is_null() || len == 0 || (len <= DECL && feo_c1_zero(src, len) != 0) {
            return 0;
        }
        let dedicated = force != 0 || {
            let label = CStr::from_ptr(name).to_bytes();
            let key = decode(
                label.as_ptr(),
                label.strip_suffix(b"_b").unwrap_or(label).len(),
            );
            send!(guard, c"containsObject:", Id => key.0; bool)
        };
        let mut hash = 0;
        let found = feo_c1_find(banks.cache, src, len, i32::from(dedicated), &mut hash);
        let value = if let Some(found) = found.as_ref() {
            *found
        } else {
            let aligned = (len + 255) & !255;
            let needed = if dedicated {
                DECL
            } else {
                aligned + 256 + DECL
            };
            let b = banks.bank(device, needed);
            if b.is_null() {
                return -1;
            }
            let at = *banks.offset;
            let bytes = send!(b, c"contents"; *mut u8).add(at);
            ptr::copy_nonoverlapping(src, bytes, len);
            *banks.offset += if dedicated { DECL } else { aligned + 256 };
            *banks.used += len;
            *banks.count += 1;
            let entry = Constant {
                hash,
                buffer: b,
                gpu: send!(b, c"gpuAddress"; u64),
                offset: at,
                len: len as u16,
                dedicated: u8::from(dedicated),
                bytes,
            };
            feo_c1_put(banks.cache, &entry);
            entry
        };
        objc_storeStrong(output, value.buffer);
        *gpu = value.gpu;
        *offset = value.offset;
        1
    }
}

use core::{
    cell::UnsafeCell,
    ffi::c_void,
    sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, Ordering},
};

unsafe extern "C" {
    fn pthread_mutex_lock(mutex: Id) -> i32;
    fn pthread_mutex_unlock(mutex: Id) -> i32;
    fn objc_autorelease(object: Id) -> Id;
    fn objc_setAssociatedObject(object: Id, key: *const c_void, value: Id, policy: usize);
    fn CC_SHA256(bytes: *const c_void, count: u32, id: *mut u8) -> *mut u8;
    fn dispatch_release(data: Id);
    fn getenv(name: *const c_char) -> *mut c_char;
    fn getpagesize() -> i32;
    fn __error() -> *mut i32;
    fn open(path: *const c_char, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    static NSPOSIXErrorDomain: Id;
    static NSLocalizedDescriptionKey: Id;
}

const SLOT_COUNT: usize = 16;
const RESERVE: u64 = 2 << 30;
const COPY_ASSOCIATION: usize = 3;
const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 1;
const MAP_PRIVATE: i32 = 2;
const ENOMEM: i32 = 12;

#[repr(C)]
struct Map {
    data: *const u8,
    size: usize,
    base: Id,
    base_len: usize,
}

impl Map {
    unsafe fn file(loader: &Loader, fd: i32, size: usize, mode: i32) -> Option<Self> {
        let base = unsafe { (loader.mapping)(null_mut(), size, PROT_READ, mode, fd, 0) };
        (base.addr() != usize::MAX).then_some(Self {
            data: base.cast(),
            size,
            base,
            base_len: size,
        })
    }

    // On success the block owns the entire mapping, including any prefix
    // before a non-page-aligned image entry. The copying initializer instead
    // permits immediate release, even before Metal compiles the library.
    unsafe fn into_data(self, loader: &Loader, borrow: bool) -> Id {
        unsafe {
            let (base, len) = (self.base, self.base_len);
            let data = (loader.payload)(self, i32::from(borrow));
            if !borrow || data.is_null() {
                (loader.unmap)(base, len);
            }
            data
        }
    }
}

#[repr(C)]
struct Slot {
    image: AtomicPtr<c_void>,
    mutex: UnsafeCell<[u64; 8]>,
    state: AtomicI32,
    base: UnsafeCell<*const u8>,
    length: UnsafeCell<usize>,
}
const _: () = {
    assert!(size_of::<Slot>() == 96);
    assert!(core::mem::offset_of!(Slot, state) == 72);
    assert!(core::mem::offset_of!(Slot, base) == 80);
    assert!(size_of::<Map>() == 32);
};

struct Locked<'a>(&'a Slot);

impl Slot {
    unsafe fn lock(&self) -> Locked<'_> {
        unsafe { pthread_mutex_lock(self.mutex.get().cast()) };
        Locked(self)
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0.mutex.get().cast()) };
    }
}

#[repr(C)]
struct Loader {
    directory: *mut Id,
    siblings: *mut Id,
    device: *const Id,
    data: *mut Id,
    slots: *const Slot,
    copy: *const AtomicI32,
    loaded: *const AtomicU64,
    bytes: *const AtomicU64,
    failed: *const AtomicU64,
    failed_bytes: *const AtomicU64,
    tag: *const c_void,
    sha: *const c_void,
    file: *const c_void,
    sibling: unsafe extern "C" fn(Id, *mut i32) -> Id,
    open: unsafe extern "C" fn(*const c_char) -> Id,
    close: unsafe extern "C" fn(Id),
    find: unsafe extern "C" fn(Id, *const c_char) -> Id,
    map: unsafe extern "C" fn(Id, Id, *mut Map) -> i32,
    read: unsafe extern "C" fn(i32, Id, usize, i64) -> i32,
    room: unsafe extern "C" fn(*mut u64, *mut u64) -> i32,
    size: unsafe extern "C" fn(i32) -> i64,
    mapping: unsafe extern "C" fn(Id, usize, i32, i32, i32, i64) -> Id,
    unmap: unsafe extern "C" fn(Id, usize) -> i32,
    payload: unsafe extern "C" fn(Map, i32) -> Id,
    subrange: unsafe extern "C" fn(Id, usize, usize) -> Id,
    trailer_data: unsafe extern "C" fn(Id) -> Id,
    trailer_map: unsafe extern "C" fn(Id, *mut Map, *mut i32) -> i32,
    live: unsafe extern "C" fn(Id) -> Id,
    compile: unsafe extern "C" fn(Id, *mut Id) -> Id,
    log: unsafe extern "C" fn(*const c_char, ...),
}

struct FileEntry {
    image: Id,
    entry: Id,
    slot: usize,
}

impl FileEntry {
    unsafe fn fd(&self) -> i32 {
        unsafe { *self.image.cast::<i32>() }
    }

    // Entries are packed, unlike the index header.
    unsafe fn span(&self) -> [usize; 2] {
        unsafe { self.entry.cast::<[usize; 2]>().read_unaligned() }
    }
}

unsafe fn length(s: Id) -> usize {
    unsafe { send!(s, c"length"; usize) }
}

unsafe fn append(s: Id, suffix: &CStr) -> Id {
    unsafe { send!(s, c"stringByAppendingString:", Id => string(suffix); Id) }
}

unsafe fn under(path: Id, dir: Id) -> bool {
    unsafe {
        let n = length(dir);
        !dir.is_null()
            && length(path) > n
            && send!(path, c"hasPrefix:", Id => dir; bool)
            && send!(path, c"characterAtIndex:", usize => n; u16) == u16::from(b'/')
    }
}

unsafe fn leaf(path: Id) -> Id {
    unsafe { send!(path, c"lastPathComponent"; Id) }
}

unsafe fn path_bytes(path: Id) -> *const c_char {
    unsafe { send!(path, c"fileSystemRepresentation"; *const c_char) }
}

unsafe fn file_data(path: Id) -> Id {
    unsafe { send!(class(c"NSData"), c"dataWithContentsOfFile:", Id => path; Id) }
}

impl Loader {
    unsafe fn directory_for(&self, path: Id) -> Option<(usize, Id)> {
        unsafe {
            if under(path, *self.directory) {
                return Some((0, *self.directory));
            }
            let siblings = *self.siblings;
            for i in 0..count(siblings) {
                let sibling = send!(siblings, c"objectAtIndexedSubscript:", usize => i; Id);
                let mut slot = 0;
                let dir = (self.sibling)(sibling, &mut slot);
                if (slot as usize) < SLOT_COUNT && under(path, dir) {
                    return Some((slot as usize, dir));
                }
            }
            None
        }
    }

    // A failed open is deliberately retried. A packer can publish the image
    // while this process is still reading a loose shader directory.
    unsafe fn image(&self, path: Id, output: *mut Id) -> Option<FileEntry> {
        unsafe {
            if !output.is_null() {
                *output = null_mut();
            }
            let (slot, dir) = self.directory_for(path)?;
            let index = &*self.slots.add(slot);
            let mut image = index.image.load(Ordering::Acquire);
            if image.is_null() {
                let _guard = index.lock();
                image = index.image.load(Ordering::Acquire);
                if image.is_null() {
                    image = (self.open)(path_bytes(append(dir, c".img")));
                    if image.is_null() {
                        return None;
                    }
                    index.image.store(image, Ordering::Release);
                }
            }
            if !output.is_null() {
                *output = image;
            }
            let entry = (self.find)(image, utf8(leaf(path)));
            (!entry.is_null()).then_some(FileEntry { image, entry, slot })
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_image(loader: &Loader, path: Id, output: *mut Id) -> Id {
    unsafe { loader.image(path, output).map_or(null_mut(), |e| e.entry) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_reset_images(loader: &Loader) {
    // The renderer stops all readers before teardown. dispatch_data objects
    // retained by Metal can still outlive the slots and their descriptors.
    unsafe {
        for i in 0..SLOT_COUNT {
            let slot = &*loader.slots.add(i);
            let old = {
                let _guard = slot.lock();
                let old = slot.image.swap(null_mut(), Ordering::AcqRel);
                slot.state.store(0, Ordering::Release);
                *slot.base.get() = ptr::null();
                *slot.length.get() = 0;
                objc_storeStrong(loader.data.add(i), null_mut());
                old
            };
            (loader.close)(old);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_data(loader: &Loader, path: Id) -> Id {
    unsafe {
        let file = file_data(path);
        if !file.is_null() {
            return file;
        }
        let entry = loader.image(path, null_mut());
        if let Some(ref e) = entry {
            let [offset, size] = e.span();
            let data = send!(class(c"NSMutableData"), c"dataWithLength:", usize => size; Id);
            let bytes = send!(data, c"mutableBytes"; Id);
            if (loader.read)(e.fd(), bytes, size, offset as i64) != 0 {
                return data;
            }
        }
        let trailer = (loader.trailer_data)(path);
        if !trailer.is_null() || entry.is_some() {
            return trailer;
        }
        let live = (loader.live)(leaf(path));
        if live.is_null() {
            null_mut()
        } else {
            file_data(live)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_copy_mode(loader: &Loader) -> i32 {
    unsafe {
        let cache = &*loader.copy;
        let mut mode = cache.load(Ordering::Relaxed);
        if mode < 0 {
            let value = getenv(c"DM_MSL_LIB_COPY".as_ptr());
            mode = if value.is_null() || *value == 0 {
                0
            } else if CStr::from_ptr(value) == c"0" {
                2
            } else {
                1
            };
            cache.store(mode, Ordering::Relaxed);
        }
        mode
    }
}

fn mib(n: u64) -> f64 {
    n as f64 / 1048576.0
}

fn mapped_bytes(length: u64, page: u64) -> Option<u64> {
    length.checked_next_multiple_of(page)
}

impl Loader {
    // Only the first library request considers whole-image mapping. Keep a
    // 2 GiB contiguous reserve after page rounding for later runtime storage.
    unsafe fn map_whole(&self, e: &FileEntry, slot: &Slot) -> bool {
        unsafe {
            if feo_m3_copy_mode(self) == 1 {
                return false;
            }
            let size = (self.size)(e.fd());
            if size <= 0 {
                return false;
            }
            let len = size as u64;
            let bytes = mapped_bytes(len, getpagesize() as u64);
            let mut available = 0;
            let mut largest = 0;
            let have_vm = bytes.is_some() && (self.room)(&mut available, &mut largest) != 0;
            if !have_vm || bytes.is_none_or(|b| b > largest || RESERVE > largest - b) {
                let why = if have_vm {
                    c"largest gap"
                } else {
                    c"address-space bounds unavailable, gap"
                };
                (self.log)(c"[dm] [nvn-mtl] shader library image: not mapped whole (%.1f MiB; %s %.1f MiB, reserve %.1f MiB): loading libraries one by one".as_ptr(),
                    mib(len), why.as_ptr(), mib(largest), mib(RESERVE));
                return false;
            }
            let Some(map) = Map::file(self, e.fd(), len as usize, MAP_SHARED) else {
                (self.log)(c"[dm] [nvn-mtl] shader library image: whole-image mmap failed (%.1f MiB, errno %d): loading libraries one by one".as_ptr(),
                    mib(len), *__error());
                return false;
            };
            let base = map.data;
            let data = map.into_data(self, true);
            if data.is_null() {
                (self.log)(c"[dm] [nvn-mtl] shader library image: whole-image data wrapper failed (%.1f MiB): loading libraries one by one".as_ptr(),
                    mib(len));
                return false;
            }
            *slot.base.get() = base;
            *slot.length.get() = len as usize;
            objc_storeStrong(self.data.add(e.slot), data);
            dispatch_release(data);
            (self.log)(c"[dm] [nvn-mtl] shader library image: mapped whole (%.1f MiB; largest gap %.1f MiB, reserve %.1f MiB): libraries are slices of it".as_ptr(),
                mib(len), mib(largest), mib(RESERVE));
            true
        }
    }

    unsafe fn whole(&self, e: &FileEntry) -> Option<(*const u8, Id, usize, usize)> {
        unsafe {
            let slot = &*self.slots.add(e.slot);
            let mut state = slot.state.load(Ordering::Acquire);
            if state == 0 {
                let _guard = slot.lock();
                state = slot.state.load(Ordering::Relaxed);
                if state == 0 {
                    state = if self.map_whole(e, slot) { 1 } else { 2 };
                    slot.state.store(state, Ordering::Release);
                }
            }
            if state != 1 {
                return None;
            }
            let [offset, size] = e.span();
            let length = *slot.length.get();
            if size == 0 || offset > length || size > length - offset {
                return None;
            }
            Some((
                (*slot.base.get()).add(offset),
                *self.data.add(e.slot),
                offset,
                size,
            ))
        }
    }
}

// Associated names must stay byte-for-byte stable across prewarm, capture
// and archive export. The short name uses lowercase, the full name uppercase.
fn tag_strings(digest: &[u8; 32]) -> ([u8; 33], [u8; 65]) {
    let mut short = [0; 33];
    let mut full = [0; 65];
    for (&b, pair) in digest.iter().zip(full.as_chunks_mut::<2>().0) {
        pair[0] = b"0123456789ABCDEF"[usize::from(b >> 4)];
        pair[1] = b"0123456789ABCDEF"[usize::from(b & 15)];
    }
    short[..32].copy_from_slice(&full[..32]);
    short.make_ascii_lowercase();
    (short, full)
}

unsafe fn digest(bytes: *const u8, len: usize) -> [u8; 32] {
    let mut hash = [0; 32];
    unsafe { CC_SHA256(bytes.cast(), len as u32, hash.as_mut_ptr()) };
    hash
}

unsafe fn failure(error: *mut Id, code: i32, path: Id, message: &CStr) -> Id {
    if !error.is_null() {
        unsafe {
            let info = if path.is_null() {
                null_mut()
            } else {
                let description =
                    send!(string(message), c"stringByAppendingString:", Id => path; Id);
                send!(class(c"NSDictionary"), c"dictionaryWithObject:forKey:", Id => description, Id => NSLocalizedDescriptionKey; Id)
            };
            *error = send!(class(c"NSError"), c"errorWithDomain:code:userInfo:",
                Id => NSPOSIXErrorDomain, isize => code as isize, Id => info; Id);
        }
    }
    null_mut()
}

impl Loader {
    unsafe fn mark(&self, library: Id, path: Id) -> Id {
        unsafe {
            let file = leaf(path);
            let n = length(file);
            if !library.is_null() && n != 0 {
                objc_setAssociatedObject(library, self.file, file, COPY_ASSOCIATION);
                let label = sel_registerName(c"setLabel:".as_ptr());
                if send!(library, c"respondsToSelector:", Id => label; bool) {
                    let stem =
                        if n > 9 && send!(file, c"hasSuffix:", Id => string(c".metallib"); bool) {
                            send!(file, c"substringToIndex:", usize => n - 9; Id)
                        } else {
                            file
                        };
                    send!(library, c"setLabel:", Id => stem; ());
                }
            }
            library
        }
    }

    unsafe fn library(
        &self,
        data: Id,
        size: usize,
        error: *mut Id,
        get_digest: impl FnOnce() -> [u8; 32],
    ) -> Id {
        unsafe {
            if data.is_null() {
                (*self.failed).fetch_add(1, Ordering::Relaxed);
                (*self.failed_bytes).fetch_add(size as u64, Ordering::Relaxed);
                return failure(error, ENOMEM, null_mut(), c"");
            }
            let lib =
                send!(*self.device, c"newLibraryWithData:error:", Id => data, *mut Id => error; Id);
            if !lib.is_null() {
                let (low, up) = tag_strings(&get_digest());
                let short = string(CStr::from_bytes_with_nul_unchecked(&low));
                let full = string(CStr::from_bytes_with_nul_unchecked(&up));
                objc_setAssociatedObject(lib, self.tag, short, COPY_ASSOCIATION);
                objc_setAssociatedObject(lib, self.sha, full, COPY_ASSOCIATION);
                (*self.loaded).fetch_add(1, Ordering::Relaxed);
                (*self.bytes).fetch_add(size as u64, Ordering::Relaxed);
            }
            dispatch_release(data);
            objc_autorelease(lib)
        }
    }

    unsafe fn load_map(&self, map: Map, error: *mut Id) -> Id {
        unsafe {
            // Copy mode drops its mapping before the device call.
            let size = map.size;
            let hash = digest(map.data, size);
            let data = map.into_data(self, feo_m3_copy_mode(self) != 1);
            self.library(data, size, error, || hash)
        }
    }

    unsafe fn load_image(&self, entry: &FileEntry, error: *mut Id) -> Option<Id> {
        unsafe {
            if let Some((bytes, data, offset, len)) = self.whole(entry) {
                let part = (self.subrange)(data, offset, len);
                return Some(self.library(part, len, error, || digest(bytes, len)));
            }
            let mut map = core::mem::MaybeUninit::uninit();
            if (self.map)(entry.image, entry.entry, map.as_mut_ptr()) == 0 {
                return None;
            }
            Some(self.load_map(map.assume_init(), error))
        }
    }

    unsafe fn live_source(&self, live: Id, path: Id, error: *mut Id) -> Option<Id> {
        unsafe {
            let base = send!(live, c"stringByDeletingPathExtension"; Id);
            let source = send!(class(c"NSString"), c"stringWithContentsOfFile:encoding:error:",
                Id => append(base, c".runtime.metal"), usize => UTF8, *mut Id => null_mut(); Id);
            (!source.is_null()).then(|| self.mark((self.compile)(source, error), path))
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_mark(loader: &Loader, library: Id, path: Id) -> Id {
    unsafe { loader.mark(library, path) }
}

// Search loose files first so a partial build overrides the image. A failed
// mapping of an existing entry must never select an unrelated live shader.
// The descriptor is always closed before passing a library to Metal.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_load(loader: &Loader, path: Id, error: *mut Id) -> Id {
    unsafe {
        let mut fd = open(path_bytes(path), 0);
        if fd < 0 {
            let open_errno = *__error();
            let entry = loader.image(path, null_mut());
            if let Some(ref entry) = entry
                && let Some(lib) = loader.load_image(entry, error)
            {
                return loader.mark(lib, path);
            }
            let mut map = core::mem::MaybeUninit::uninit();
            let mut in_trailer = 0;
            if (loader.trailer_map)(path, map.as_mut_ptr(), &mut in_trailer) != 0 {
                return loader.load_map(map.assume_init(), error);
            }
            if entry.is_none() && in_trailer == 0 {
                let live = (loader.live)(leaf(path));
                if live.is_null() {
                    *__error() = open_errno;
                } else {
                    fd = open(path_bytes(live), 0);
                    if fd < 0
                        && let Some(lib) = loader.live_source(live, path, error)
                    {
                        return lib;
                    }
                }
            }
        }
        let len = if fd < 0 { -1 } else { (loader.size)(fd) };
        if len <= 0 {
            if fd >= 0 {
                close(fd);
            }
            return failure(error, *__error(), path, c"cannot open ");
        }
        let map = Map::file(loader, fd, len as usize, MAP_PRIVATE);
        let map_errno = *__error();
        close(fd);
        match map {
            Some(map) => loader.mark(loader.load_map(map, error), path),
            None => failure(error, map_errno, path, c"mmap failed "),
        }
    }
}

unsafe extern "C" {
    fn _NSGetExecutablePath(buf: *mut c_char, len: *mut u32) -> i32;
    fn dirname(path: *mut c_char) -> *mut c_char;
}

#[repr(C)]
struct Routes {
    index: *const Index,
    loader: *const Loader,
    path: *mut Id,
    count: *const usize,
    missing: unsafe extern "C" fn() -> i32,
    column: unsafe extern "C" fn(*const c_char, *const c_char, *mut c_char, usize) -> i32,
    programs: unsafe extern "C" fn(),
    register: unsafe extern "C" fn(i32, u8, Id, Id),
    primary: unsafe extern "C" fn(Id, Id, Id),
}

unsafe fn concat(left: Id, right: Id) -> Id {
    unsafe { send!(left, c"stringByAppendingString:", Id => right; Id) }
}

unsafe fn env_string(key: &CStr) -> Option<Id> {
    unsafe {
        let value = getenv(key.as_ptr());
        (!value.is_null()).then(|| string(CStr::from_ptr(value)))
    }
}

unsafe fn default_map(game: Id) -> Id {
    let mut buf = [0; 4096];
    let mut n = buf.len() as u32;
    unsafe {
        if _NSGetExecutablePath(buf.as_mut_ptr(), &mut n) != 0 {
            return null_mut();
        }
        let dir = string(CStr::from_ptr(dirname(buf.as_mut_ptr())));
        append(concat(append(dir, c"/../games/"), game), c"/shader_map.tsv")
    }
}

unsafe fn default_cache() -> Id {
    // Preserve the existing system-encoding fallback for DM_ROOT and HOME.
    // Explicit library directories and program-table paths are always UTF-8.
    unsafe {
        let format: unsafe extern "C" fn(Id, Id, Id, ...) -> Id =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let mut root = getenv(c"DM_ROOT".as_ptr()).cast_const();
        let mut suffix = c"";
        if root.is_null() {
            root = getenv(c"HOME".as_ptr());
            if root.is_null() {
                root = c"".as_ptr();
            }
            suffix = c"/dm-work";
        }
        format(
            class(c"NSString"),
            sel_registerName(c"stringWithFormat:".as_ptr()),
            string(c"%s%s/build/cache/metal_shader_cache"),
            root,
            suffix.as_ptr(),
        )
    }
}

unsafe fn exists(path: Id) -> bool {
    unsafe {
        let fm = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        send!(fm, c"fileExistsAtPath:", Id => path; bool)
    }
}

unsafe fn add_map(index: &Index, raw: Id, slot: u8) -> usize {
    unsafe { feo_m3_index(index, send!(raw, c"bytes"; *const u8), length(raw), slot) }
}

struct Application<'a> {
    routes: &'a Routes,
    primary: i32,
    suffix: Id,
}

impl Application<'_> {
    unsafe fn column(&self, row: *const c_char, key: &CStr) -> Option<Id> {
        let mut buf = [0; 2048];
        unsafe {
            if (self.routes.column)(row, key.as_ptr(), buf.as_mut_ptr(), buf.len()) == 0 {
                return None;
            }
            Some(string(CStr::from_ptr(buf.as_ptr())))
        }
    }

    unsafe fn sibling(&self, program: i32, row: *const c_char) {
        let routes = self.routes;
        unsafe {
            let loader = &*routes.loader;
            let siblings = *loader.siblings;
            let slot = count(siblings) + 1;
            if program == self.primary || slot >= SLOT_COUNT {
                return;
            }
            let Some(map) = self.column(row, c"DM_NVN_SHMAP") else {
                return;
            };
            let Some(base) = self.column(row, c"DM_MSL_DIR") else {
                return;
            };
            let dir = concat(base, self.suffix);
            if send!(dir, c"isEqualToString:", Id => *loader.directory; bool) {
                return;
            }
            for i in 0..slot - 1 {
                let item = send!(siblings, c"objectAtIndexedSubscript:", usize => i; Id);
                let mut existing = 0;
                let other = (loader.sibling)(item, &mut existing);
                if send!(other, c"isEqualToString:", Id => dir; bool) {
                    return;
                }
            }
            if !exists(dir) && !exists(append(dir, c".img")) {
                (loader.log)(c"[dm] [nvn-mtl] sibling shader library (program %d): none at %s (a folder or a .img file); a shader only that program's library has will be missing".as_ptr(), program, utf8(dir));
                return;
            }
            let raw = file_data(map);
            if length(raw) == 0 {
                return;
            }
            ensure(loader.siblings, c"NSMutableArray");
            let added = add_map(&*routes.index, raw, slot as u8);
            if added == 0 {
                return;
            }
            (routes.register)(program, slot as u8, map, dir);
            (loader.log)(c"[dm] [nvn-mtl] sibling shader library (program %d): +%lu entries (%s), metallib directory %s".as_ptr(),
                program, added, utf8(map), utf8(dir));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_add_sibling(
    routes: &Routes,
    primary: i32,
    chain: *const c_char,
    program: i32,
    row: *const c_char,
) {
    unsafe {
        let suffix = append(string(c"/b-"), CStr::from_ptr(chain));
        Application {
            routes,
            primary,
            suffix,
        }
        .sibling(program, row)
    }
}

// The shader-map unfair lock serializes primary and sibling registration.
// Merge siblings in file order after the primary tables. A library with no
// new keys never gets a slot or opens its image.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_routes_read(
    routes: &Routes,
    game_id: *const c_char,
    chain: *const c_char,
) {
    unsafe {
        let loader = &*routes.loader;
        let index = &*routes.index;
        let game = string(CStr::from_ptr(game_id));
        let path = env_string(c"DM_NVN_SHMAP").unwrap_or_else(|| default_map(game));
        let raw = file_data(path);
        if raw.is_null() {
            (loader.log)(c"[dm] [nvn-mtl] FATAL cannot read the shader map %s (DM_NVN_SHMAP can name another)".as_ptr(), utf8(path));
            std::process::abort();
        }
        let owner = send!(class(c"NSMutableDictionary"), c"dictionary"; Id);
        objc_storeStrong(index.owner, owner);
        objc_storeStrong(index.stages, owner);
        add_map(index, raw, 0);
        objc_storeStrong(routes.path, path);
        let suffix = append(string(c"/b-"), CStr::from_ptr(chain));
        let base = env_string(c"DM_MSL_DIR").unwrap_or_else(|| default_cache());
        let dir = concat(base, suffix);
        objc_storeStrong(loader.directory, dir);
        if !exists(dir) {
            let image = append(dir, c".img");
            if exists(image) {
                (loader.log)(
                    c"[dm] [nvn-mtl] shader libraries: one file, %s".as_ptr(),
                    utf8(image),
                );
            } else if (routes.missing)() == 0 {
                (loader.log)(c"[dm] [nvn-mtl] [RED] shader library %s (a folder or a .img file) does not exist: translation chain version %s of this source tree has not been built yet (dm/gfx/tools/dmsh_build.py)".as_ptr(), utf8(dir), chain);
            }
        }
        (routes.primary)(path, dir, game);
        (routes.programs)();
        let entries = count(*index.stages) + if index.owns_table() { *routes.count } else { 0 };
        (loader.log)(c"[dm] [nvn-mtl] shader route B (translated Switch originals): shader map %lu entries (%s), metallib directory %s".as_ptr(),
            entries, utf8(path), utf8(dir));
    }
}

unsafe extern "C" {
    fn fopen(path: *const c_char, mode: *const c_char) -> Id;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_record_file(file: &mut Id, checked: &mut i32) -> Id {
    if *checked == 0 {
        *checked = 1;
        unsafe {
            let path = getenv(c"DM_PSO_RECORD".as_ptr());
            if !path.is_null() && *path != 0 {
                *file = fopen(path, c"a".as_ptr());
            }
        }
    }
    *file
}

// A device reset starts a new generation even if the depth convention has
// not changed. In contrast a same-device change must report stale shaders.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_depth(
    current: &AtomicI32,
    loaded: &AtomicI32,
    generation: *const core::sync::atomic::AtomicU32,
    on: i32,
    log: unsafe extern "C" fn(*const c_char, ...),
) {
    if let Some(generation) = unsafe { generation.as_ref() } {
        generation.fetch_add(1, Ordering::SeqCst);
        loaded.store(0, Ordering::SeqCst);
    }
    if current.swap(on, Ordering::SeqCst) == on {
        return;
    }
    let message = if on == 0 {
        c"near=-w (GL), vertex shaders use the main0 entry"
    } else {
        c"near=0, vertex shaders use the main0_z entry"
    };
    unsafe { log(c"[dm] [nvn-mtl] depth mode: %s".as_ptr(), message.as_ptr()) };
    if generation.is_null() {
        let n = loaded.load(Ordering::SeqCst);
        if n != 0 {
            unsafe {
                log(c"[dm] [nvn-mtl] [RED] depth mode changed after %d vertex shaders were loaded: they keep the old convention".as_ptr(), n)
            };
        }
    }
}
