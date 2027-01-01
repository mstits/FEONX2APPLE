// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal pipeline prewarm, shader load coalescing, archive adoption and publication.
//! The renderer owns all global slots. Objects returned through the C ABI are +0.
use crate::metal_helpers::{Map, nvn_hm_clear};
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    collections::HashSet,
    ffi::{CStr, CString, c_char},
    ptr::null_mut,
    slice,
    sync::atomic::{
        AtomicI32, AtomicI64, AtomicU32, AtomicU64,
        Ordering::{Relaxed, Release, SeqCst},
    },
};

type Text = *const c_char;
type Slot = *mut Id;
type Flag = *const AtomicI32;
const UTF8: usize = 4;
const LITERAL_SEARCH: usize = 2;

const _: () = {
    assert!(size_of::<Load>() == 31 * 8);
    assert!(size_of::<Reader>() == 5 * 8);
    assert!(size_of::<Finish>() == 18 * 8);
    assert!(size_of::<Archives>() == 31 * 8);
    assert!(size_of::<List>() == 88);
    assert!(size_of::<Job>() == 40);
};

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(token: Id);
    fn objc_retain(object: Id) -> Id;
    fn objc_autorelease(object: Id) -> Id;
    fn objc_storeStrong(slot: Slot, value: Id);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn dispatch_group_create() -> Id;
    fn dispatch_group_enter(group: Id);
    fn dispatch_group_wait(group: Id, timeout: u64) -> isize;
    fn dispatch_group_leave(group: Id);
    fn dm_log(format: Text, ...);
    fn dm_sh_chain() -> Text;
    fn hybrid_on() -> i32;
    fn shader_load_z(key: Id, stage: i32, layer: i32, zero: i32, generation: u32) -> Id;

    #[link_name = "feo_pipeline_load"]
    static LOAD: Load;
    #[link_name = "feo_pipeline_list"]
    static LIST: Reader;
    #[link_name = "feo_pipeline_archives"]
    static ARCH: Archives;
}

macro_rules! log {
    ($format:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $format, "\0").as_ptr().cast() $(, $arg)*)
    };
}

// Public ivars have relocatable offsets on the non-fragile Objective-C ABI.
macro_rules! field {
    ($object:expr, $name:literal, $ty:ty) => {{
        unsafe extern "C" {
            #[link_name = concat!("OBJC_IVAR_$_", $name)]
            static OFFSET: u32;
        }
        $object.byte_add(OFFSET as usize).cast::<$ty>()
    }};
}

struct Lock(*mut u32);
impl Lock {
    unsafe fn take(lock: *mut u32) -> Self {
        unsafe {
            os_unfair_lock_lock(lock);
        }
        Self(lock)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            os_unfair_lock_unlock(self.0);
        }
    }
}

unsafe fn count(obj: Id) -> usize {
    unsafe { send!(obj, c"count"; usize) }
}
unsafe fn at(array: Id, i: usize) -> Id {
    unsafe { send!(array, c"objectAtIndex:", usize => i; Id) }
}
unsafe fn objects(array: Id) -> impl ExactSizeIterator<Item = Id> {
    (0..unsafe { count(array) }).map(move |i| unsafe { at(array, i) })
}
unsafe fn add(array: Id, item: Id) {
    unsafe { send!(array, c"addObject:", Id => item; ()) }
}
unsafe fn array(cap: usize) -> Id {
    unsafe {
        send!(objc_getClass(c"NSMutableArray".as_ptr()), c"arrayWithCapacity:", usize => cap; Id)
    }
}
unsafe fn utf8(s: Id) -> Text {
    unsafe { send!(s, c"UTF8String"; Text) }
}
unsafe fn from_bytes(bytes: *const u8, len: usize) -> Id {
    unsafe {
        let alloc = send!(objc_getClass(c"NSString".as_ptr()), c"alloc"; Id);
        objc_autorelease(
            send!(alloc, c"initWithBytes:length:encoding:", *const u8 => bytes, usize => len, usize => UTF8; Id),
        )
    }
}
unsafe fn nsnull() -> Id {
    unsafe { send!(objc_getClass(c"NSNull".as_ptr()), c"null"; Id) }
}

#[repr(C)]
struct Load {
    dictionary: Slot,
    loads: Slot,
    items: Slot,
    dict_lock: *mut u32,
    item_lock: *mut u32,
    seen_lock: *mut u32,
    base_lock: *mut u32,
    seen: *mut Map,
    archived: *mut Map,
    warm: *mut Map,
    trimmed: *mut Map,
    arch_count: *const AtomicU32,
    done: *const AtomicI64,
    reset: [Flag; 4],
    compile_only: Flag,
    ready: Flag,
    totals: [*const AtomicU64; 5],
    shaders: *const AtomicU64,
    tool: *const i32,
    device: Slot,
    release: unsafe extern "C" fn(Id),
    key: unsafe extern "C" fn(Id, i32, i32) -> Id,
    pull: unsafe extern "C" fn(Id),
    small: unsafe extern "C" fn(u64) -> i32,
}

unsafe fn compile_only() -> bool {
    unsafe { *LOAD.tool != 0 || (*LOAD.compile_only).load(Relaxed) != 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_load_begin() {
    unsafe {
        let class = objc_getClass(c"NSMutableDictionary".as_ptr());
        for slot in [LOAD.dictionary, LOAD.loads] {
            objc_storeStrong(slot, send!(class, c"dictionary"; Id));
        }
        (*LOAD.done).store(0, SeqCst);
        for flag in LOAD.reset {
            (*flag).store(0, SeqCst);
        }
        for total in LOAD.totals {
            (*total).store(0, SeqCst);
        }
        (*LOAD.compile_only).store(0, SeqCst);
        {
            let _guard = Lock::take(LOAD.seen_lock);
            nvn_hm_clear(LOAD.seen, None);
        }
        let _guard = Lock::take(LOAD.base_lock);
        nvn_hm_clear(LOAD.archived, None);
        nvn_hm_clear(LOAD.warm, Some(LOAD.release));
        nvn_hm_clear(LOAD.trimmed, None);
        (*LOAD.arch_count).store(0, Relaxed);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_shader_z(key: Id, stage: i32, zero: i32, generation: u32) -> Id {
    unsafe {
        let ck = (LOAD.key)(key, stage, zero);
        let guard = Lock::take(LOAD.dict_lock);
        let cache = *LOAD.dictionary;
        let hit = send!(cache, c"objectForKey:", Id => ck; Id);
        if !hit.is_null() {
            // Compile-only workers may evict this entry as soon as the lock drops.
            return if hit == nsnull() {
                null_mut()
            } else {
                objc_autorelease(objc_retain(hit))
            };
        }
        let loads = *LOAD.loads;
        let pending = send!(loads, c"objectForKey:", Id => ck; Id);
        if !pending.is_null() {
            let held = Owned(objc_retain(pending));
            drop(guard);
            dispatch_group_wait(*field!(held.0, "WarmLoad.done", Id), u64::MAX);
            return objc_autorelease(objc_retain(*field!(held.0, "WarmLoad.shader", Id)));
        }
        let owner = Owned(send!(objc_getClass(c"WarmLoad".as_ptr()), c"new"; Id));
        let group = dispatch_group_create();
        // Transfer the create reference to the fresh object's strong slot.
        field!(owner.0, "WarmLoad.done", Id).write(group);
        dispatch_group_enter(group);
        send!(loads, c"setObject:forKey:", Id => owner.0, Id => ck; ());
        drop(guard);

        let shader = shader_load_z(key, stage, 0, zero, generation);
        let transient = compile_only();
        if !shader.is_null() {
            if !transient
                && *field!(shader, "NvShader.stage", i8) == 0
                && *field!(shader, "NvShader.has_pull", i8) != 0
                && *field!(shader, "NvShader.layer_out", i8) == 0
                && hybrid_on() != 0
            {
                (LOAD.pull)(shader);
            }
            (*LOAD.shaders).fetch_add(1, SeqCst);
        }
        let _guard = Lock::take(LOAD.dict_lock);
        if transient {
            let working_set = send!(*LOAD.device, c"recommendedMaxWorkingSetSize"; u64);
            let cap = if (LOAD.small)(working_set) != 0 {
                2048
            } else {
                8192
            };
            if count(cache) >= cap {
                send!(cache, c"removeAllObjects"; ());
            }
        }
        let entry = if shader.is_null() { nsnull() } else { shader };
        send!(cache, c"setObject:forKey:", Id => entry, Id => ck; ());
        objc_storeStrong(field!(owner.0, "WarmLoad.shader", Id), shader);
        send!(loads, c"removeObjectForKey:", Id => ck; ());
        dispatch_group_leave(group);
        shader
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_enqueue(item: Id) {
    unsafe {
        let _guard = Lock::take(LOAD.item_lock);
        // Prefetch may finish before submission or without a manifest.
        if (*LOAD.items).is_null() {
            objc_storeStrong(LOAD.items, array(0));
        }
        add(*LOAD.items, item);
        (*LOAD.ready).store(1, Release);
    }
}

type Decode = unsafe extern "C" fn(i32, Text, *mut u8) -> i32;
#[repr(C)]
struct Reader {
    stale: *const AtomicU64,
    decode: Decode,
    stage: unsafe extern "C" fn(Id) -> Id,
    row: unsafe extern "C" fn(*const u8) -> Id,
    create: unsafe extern "C" fn() -> Id,
}

// Same normalized 512-byte keys and callbacks as metal_late_warm.
#[repr(C)]
struct List {
    out: Id,
    stale: *const AtomicU64,
    max: i64,
    lines: i64,
    skipped: i64,
    count: usize,
    seed: i32,
    whole: i32,
    capped: i32,
    decode: Decode,
    stage: unsafe extern "C" fn(*const u8, usize) -> i32,
    emit: unsafe extern "C" fn(Id, usize, i32, *const u8, usize, *const u8),
}

unsafe extern "C" fn stage(name: *const u8, len: usize) -> i32 {
    unsafe {
        let value = (LIST.stage)(from_bytes(name, len));
        if value.is_null() {
            return 0;
        }
        match CStr::from_ptr(utf8(value)).to_bytes() {
            b"compute" => 1,
            b"pixel" => 2,
            b"geometry" => 3,
            b"task" => 4,
            b"mesh" => 5,
            _ => 6,
        }
    }
}

unsafe fn shader_key(bytes: *const u8) -> Id {
    unsafe {
        let name = slice::from_raw_parts(bytes, 24);
        from_bytes(bytes, name.iter().position(|&b| b == 0).unwrap_or(24))
    }
}

unsafe extern "C" fn emit(
    tasks: Id,
    index: usize,
    kind: i32,
    name: *const u8,
    len: usize,
    key: *const u8,
) {
    unsafe {
        let data = if key.is_null() {
            null_mut()
        } else {
            (LIST.row)(key)
        };
        if index < count(tasks) {
            add(*field!(at(tasks, index), "WarmTask.rs", Id), data);
            return;
        }
        let t = Owned(send!(objc_getClass(c"WarmTask".as_ptr()), c"new"; Id));
        *field!(t.0, "WarmTask.kind", i32) = kind;
        let name = if name.is_null() {
            null_mut()
        } else {
            from_bytes(name, len)
        };
        if kind == 2 {
            objc_storeStrong(field!(t.0, "WarmTask.key", Id), name);
            *field!(t.0, "WarmTask.stage", i32) = 5;
        } else {
            objc_storeStrong(field!(t.0, "WarmTask.vkey", Id), shader_key(key));
            objc_storeStrong(field!(t.0, "WarmTask.fkey", Id), shader_key(key.add(24)));
            objc_storeStrong(field!(t.0, "WarmTask.tkey", Id), name);
            let rows = array(1);
            add(rows, data);
            objc_storeStrong(field!(t.0, "WarmTask.rs", Id), rows);
        }
        add(tasks, t.0);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_parse_datas_ex(
    datas: Id,
    labels: Id,
    max: i64,
    lines: *mut i64,
    skipped: *mut i64,
    seen: Id,
    seed: i32,
) -> Id {
    unsafe {
        let out = if seed != 0 { null_mut() } else { array(0) };
        let seen = if seen.is_null() {
            (LIST.create)()
        } else {
            seen
        };
        let mut list = List {
            out,
            stale: LIST.stale,
            max,
            lines: 0,
            skipped: 0,
            count: 0,
            seed,
            whole: compile_only() as i32,
            capped: 0,
            decode: LIST.decode,
            stage,
            emit,
        };
        let label_count = count(labels);
        for (i, data) in objects(datas).enumerate() {
            if list.capped != 0 {
                break;
            }
            let pool = objc_autoreleasePoolPush();
            let n = feo_warm_parse(
                *field!(seen, "WarmSeen.state", Id),
                &mut list,
                send!(data, c"bytes"; *const u8),
                send!(data, c"length"; usize),
                (i == 0) as i32,
            );
            if seed == 0 && i < label_count {
                let label = at(labels, i);
                if send!(label, c"length"; usize) > 0 {
                    log!("pipeline prewarm list %s: %lu lines", utf8(label), n);
                }
            }
            objc_autoreleasePoolPop(pool);
        }
        if seed == 0 {
            (*LOAD.reset[0]).store(list.capped, SeqCst);
            if !lines.is_null() {
                lines.write(list.lines);
            }
            if !skipped.is_null() {
                skipped.write(list.skipped);
            }
        }
        out
    }
}

#[repr(C)]
struct Job {
    shader: Id,
    task: Id,
    rows: usize,
    index: usize,
    kind: i32,
}
unsafe extern "C" {
    fn feo_warm_parse(seen: Id, list: *mut List, data: *const u8, len: usize, first: i32) -> usize;
    fn feo_warm_order(jobs: *mut Job, n: usize, compare: unsafe extern "C" fn(Id, Id, i32) -> i64);
}
unsafe extern "C" fn compare(a: Id, b: Id, literal: i32) -> i64 {
    unsafe {
        if literal != 0 {
            send!(a, c"compare:options:", Id => b, usize => LITERAL_SEARCH; i64)
        } else {
            send!(a, c"compare:", Id => b; i64)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_order(tasks: Id) -> Id {
    unsafe {
        let n = count(tasks);
        let mut jobs = Vec::new();
        if n <= 1 || jobs.try_reserve_exact(n).is_err() {
            return tasks;
        }
        for (index, t) in objects(tasks).enumerate() {
            let kind = *field!(t, "WarmTask.kind", i32);
            let shader = if kind == 2 {
                *field!(t, "WarmTask.key", Id)
            } else {
                *field!(t, "WarmTask.vkey", Id)
            };
            jobs.push(Job {
                shader,
                task: *field!(t, "WarmTask.tkey", Id),
                rows: count(*field!(t, "WarmTask.rs", Id)),
                index,
                kind,
            });
        }
        feo_warm_order(jobs.as_mut_ptr(), n, compare);
        let out = array(n);
        for job in jobs {
            add(out, at(tasks, job.index));
        }
        out
    }
}

// The open callbacks use the same snapshot and indexed-file semantics as
// startup. Publish the new arrays only when at least one archive opens.
type Open = unsafe extern "C" fn(Id, *mut Id) -> Id;
#[repr(C)]
struct Archives {
    directory: Slot,
    compiler: Slot,
    opened: Slot,
    indexed: Slot,
    run: Slot,
    prebuilt: Slot,
    index: Id,
    miss: *mut Map,
    base_lock: *mut u32,
    room: unsafe extern "C" fn(*mut u64, *mut u64) -> i32,
    install: unsafe extern "C" fn(),
    open: Open,
    now: unsafe extern "C" fn() -> u64,
    items: Slot,
    pkg_lock: *mut u32,
    stats: [*mut i32; 7],
    max_retries: *const i32,
    lost: Flag,
    depth: Flag,
    off: Flag,
    on: unsafe extern "C" fn() -> i32,
    recover: unsafe extern "C" fn() -> i32,
    valid: unsafe extern "C" fn(Id) -> i32,
    prefix: unsafe extern "C" fn(Id) -> Id,
    read: unsafe extern "C" fn(Id, *mut i32) -> Id,
}
#[repr(C)]
struct Plan {
    bundle: Id,
    parts: Id,
    prewarm: Id,
    run: Id,
}
#[derive(Default)]
#[repr(C)]
struct Budget {
    bytes: u64,
    skipped_bytes: u64,
    files: u32,
    skipped: u32,
}
#[repr(C)]
struct Batch {
    archives: Id,
    indexes: Id,
    errors: Id,
}
unsafe extern "C" {
    fn feo_arch_adopt_names(directory: Id, opened: Id, prebuilt: i32) -> Id;
    fn feo_arch_budget(directory: Id, device: Id, plan: Plan, adopt: i32, out: *mut Budget) -> i32;
    fn feo_arch_batch(directory: Id, files: Id, mode: i32, open: Open) -> Batch;
    fn feo_arch_index(map: Id, keys: Id, archive: Id, replace: i32) -> usize;
    fn arch_compat_attach(archive: Id, name: Id, size: u64, trusted: i32);
    fn arch_compat_save();
    fn arch_keys_path(path: Id) -> Id;
    fn arch_os_build() -> Id;
}
unsafe fn manager() -> Id {
    unsafe { send!(objc_getClass(c"NSFileManager".as_ptr()), c"defaultManager"; Id) }
}
unsafe fn child(dir: Id, name: Id) -> Id {
    unsafe { send!(dir, c"stringByAppendingPathComponent:", Id => name; Id) }
}
unsafe fn prefix(name: Id, pre: Id) -> bool {
    unsafe { send!(name, c"hasPrefix:", Id => pre; bool) }
}
unsafe fn size(fm: Id, path: Id) -> u64 {
    unsafe {
        let attrs =
            send!(fm, c"attributesOfItemAtPath:error:", Id => path, *mut Id => null_mut(); Id);
        send!(attrs, c"fileSize"; u64)
    }
}
unsafe fn copy_array(original: Id) -> Id {
    unsafe {
        if original.is_null() {
            array(0)
        } else {
            objc_autorelease(send!(original, c"mutableCopy"; Id))
        }
    }
}

const MIB: f64 = 1048576.0;

unsafe fn admit(dir: Id, names: Id, kind: Text) -> bool {
    // A missing VM estimate or a gap below the runtime reserve defers
    // adoption until next startup, when the normal admission checks run.
    const RESERVE: u64 = 2 << 30;
    unsafe {
        let plan = Plan {
            bundle: null_mut(),
            parts: null_mut(),
            prewarm: null_mut(),
            run: names,
        };
        let mut b = Budget::default();
        if feo_arch_budget(null_mut(), dir, plan, 1, &mut b) == 0 || b.files == 0 {
            return false;
        }
        let (mut free, mut largest) = (0, 0);
        if (ARCH.room)(&mut free, &mut largest) == 0 {
            log!(
                "pipeline archive %s: %u newly %s files (%.1f MiB) not opened in this run (address-space bounds unavailable): taken at the next start",
                utf8(dir),
                b.files,
                kind,
                b.bytes as f64 / MIB
            );
            return false;
        }
        if largest.checked_sub(b.bytes).is_none_or(|gap| gap < RESERVE) {
            log!(
                "pipeline archive %s: %u newly %s files (%.1f MiB) not opened in this run (largest address-space gap %.1f MiB, runtime reserve %.1f MiB): taken at the next start",
                utf8(dir),
                b.files,
                kind,
                b.bytes as f64 / MIB,
                largest as f64 / MIB,
                RESERVE as f64 / MIB
            );
            return false;
        }
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_adopt_files(prebuilt_only: i32) {
    unsafe {
        let dir = *ARCH.directory;
        if dir.is_null() || (*ARCH.compiler).is_null() || *LOAD.tool != 0 {
            return;
        }
        let names = feo_arch_adopt_names(dir, *ARCH.opened, prebuilt_only);
        let kind = if prebuilt_only != 0 {
            c"prebuilt"
        } else {
            c"compiled"
        }
        .as_ptr();
        if count(names) == 0 || !admit(dir, names, kind) {
            return;
        }
        let start = (ARCH.now)();
        (ARCH.install)();
        let batch = feo_arch_batch(dir, names, 0, ARCH.open);
        let indexed = copy_array(*ARCH.indexed);
        let run = copy_array(*ARCH.run);
        let prebuilt = copy_array(*ARCH.prebuilt);
        if (*ARCH.opened).is_null() {
            objc_storeStrong(
                ARCH.opened,
                send!(objc_getClass(c"NSMutableSet".as_ptr()), c"set"; Id),
            );
        }
        let (mut opened, mut with_index, mut keys, mut bytes) = (0, 0, 0usize, 0u64);
        let null = nsnull();
        let fm = manager();
        let p = string(c"p");
        for (i, name) in objects(names).enumerate() {
            let path = child(dir, name);
            let archive = at(batch.archives, i);
            if archive == null {
                let error = at(batch.errors, i);
                let text = if error == null {
                    c"not a pipeline archive".as_ptr()
                } else {
                    utf8(error)
                };
                log!(
                    "[RED] pipeline archive: newly %s file %s not usable (%s)",
                    kind,
                    utf8(path),
                    text
                );
                continue;
            }
            add(*ARCH.opened, path);
            let len = size(fm, path);
            bytes += len;
            opened += 1;
            let ix = at(batch.indexes, i);
            if ix != null {
                with_index += 1;
                arch_compat_attach(archive, name, len, 1);
                keys += feo_arch_index(ARCH.index, at(ix, 0), archive, 1);
                if send!(at(ix, 1), c"intValue"; i32) != 0 {
                    add(indexed, archive);
                    continue;
                }
            }
            let fallback = if prefix(name, p) { prebuilt } else { run };
            send!(fallback, c"insertObject:atIndex:", Id => archive, usize => 0; ());
        }
        if opened == 0 {
            return;
        }
        arch_compat_save();
        objc_storeStrong(ARCH.indexed, indexed);
        objc_storeStrong(ARCH.run, run);
        objc_storeStrong(ARCH.prebuilt, prebuilt);
        {
            let _guard = Lock::take(ARCH.base_lock);
            nvn_hm_clear(ARCH.miss, Some(LOAD.release));
        }
        log!(
            "pipeline archive %s: %d newly %s files (%d with an index of %lu pipelines), %.1f MB, opened in %.1f ms",
            utf8(dir),
            opened,
            kind,
            with_index,
            keys,
            bytes as f64 / MIB,
            ((ARCH.now)() - start) as f64 / 1e6
        );
    }
}

unsafe fn put(fm: Id, src: Id, dst: Id) -> bool {
    unsafe {
        send!(fm, c"linkItemAtPath:toPath:error:", Id => src, Id => dst, *mut Id => null_mut(); bool)
            || send!(fm, c"copyItemAtPath:toPath:error:", Id => src, Id => dst, *mut Id => null_mut(); bool)
    }
}
unsafe fn contents(fm: Id, path: Id) -> Id {
    unsafe { send!(fm, c"contentsOfDirectoryAtPath:error:", Id => path, *mut Id => null_mut(); Id) }
}
unsafe fn text(s: &str) -> Id {
    unsafe { from_bytes(s.as_ptr(), s.len()) }
}

#[derive(Default)]
struct Publication {
    files: i32,
    invalid: i32,
    bytes: u64,
    keys: HashSet<u64>,
}

impl Publication {
    unsafe fn copy(&mut self, fm: Id, name: Id, pre: Id, out: Id) {
        unsafe {
            let src = child(*ARCH.directory, name);
            if (ARCH.valid)(src) == 0 {
                self.invalid += 1;
                log!(
                    "[RED] pipeline prebuild: %s is not a pipeline archive, left out",
                    utf8(src)
                );
                return;
            }
            let tail = text(&format!("{:02}.mtl4a", self.files));
            let dst = child(out, send!(pre, c"stringByAppendingString:", Id => tail; Id));
            if !put(fm, src, dst) {
                self.invalid += 1;
                log!(
                    "[RED] pipeline prebuild: cannot put %s in %s",
                    utf8(name),
                    utf8(out)
                );
                return;
            }
            let keys = arch_keys_path(src);
            if send!(fm, c"fileExistsAtPath:", Id => keys; bool) {
                let copied = arch_keys_path(dst);
                if put(fm, keys, copied) {
                    let mut complete = 0;
                    let data = (ARCH.read)(copied, &mut complete);
                    let len = send!(data, c"length"; usize);
                    if len > 0 {
                        let bytes = slice::from_raw_parts(send!(data, c"bytes"; *const u8), len);
                        // NSData does not promise integer alignment. Collect only
                        // complete keys and avoid boxing every key as NSNumber.
                        let (keys, _) = bytes.as_chunks::<8>();
                        self.keys
                            .extend(keys.iter().copied().map(u64::from_ne_bytes));
                    }
                } else {
                    log!(
                        "[RED] pipeline prebuild: cannot put the index of %s in %s",
                        utf8(name),
                        utf8(out)
                    );
                }
            }
            let base = send!(src, c"stringByDeletingPathExtension"; Id);
            let script =
                send!(base, c"stringByAppendingPathExtension:", Id => string(c"mtl4-json"); Id);
            if !script.is_null() && send!(fm, c"fileExistsAtPath:", Id => script; bool) {
                put(
                    fm,
                    script,
                    child(out, text(&format!("prewarm-{:02}.mtl4-json", self.files))),
                );
            }
            self.bytes += size(fm, dst);
            self.files += 1;
        }
    }

    unsafe fn reconcile(&self, out: Id) -> i32 {
        const UNCONFIRMED: i32 = 3;
        const REJECTED: i32 = 4;
        unsafe {
            let (mut requested, mut published, mut recovered, mut rejected) = (0, 0, 0, 0);
            let mut lost = (*ARCH.lost).load(SeqCst);
            let mut died = 0;
            let mut missing = Vec::new();
            {
                let _guard = Lock::take(ARCH.pkg_lock);
                for item in objects(send!(*ARCH.items, c"allValues"; Id)) {
                    requested += 1;
                    let key = *field!(item, "ArchPkgItem.key", u64);
                    if self.keys.contains(&key) {
                        published += 1;
                        recovered += i32::from(*field!(item, "ArchPkgItem.retries", i32) > 0);
                        continue;
                    }
                    match *field!(item, "ArchPkgItem.state", i32) {
                        REJECTED => {
                            rejected += 1;
                            continue;
                        }
                        UNCONFIRMED => died += 1,
                        _ => lost += 1,
                    }
                    missing.push(key);
                }
            }
            for (slot, n) in ARCH
                .stats
                .into_iter()
                .zip([requested, published, recovered, lost, died, rejected])
            {
                slot.write(n);
            }
            if recovered != 0 {
                log!(
                    "pipeline prebuild: recovered %d interrupted pipeline captures in fresh periods (%d recovery rounds)",
                    recovered,
                    *ARCH.stats[6]
                );
            }
            if rejected != 0 {
                log!(
                    "pipeline prebuild: %d pipelines permanently rejected by Metal (not retried, distinct from compiler-service loss)",
                    rejected
                );
            }
            let count = lost + died;
            if count != 0 {
                if missing.len() > 8 {
                    missing.select_nth_unstable(8);
                    missing.truncate(8);
                }
                missing.sort_unstable();
                let sample = missing
                    .iter()
                    .map(|key| format!("{key:016x}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let prefix = if sample.is_empty() { c"" } else { c"; keys: " };
                let sample = CString::new(sample).unwrap();
                log!(
                    "[RED] pipeline prebuild: %d requested pipeline keys still missing from %s after up to %d retries (%d lost from interrupted periods, %d repeated compiler-service failures%s%s)",
                    count,
                    utf8(out),
                    *ARCH.max_retries,
                    lost,
                    died,
                    prefix.as_ptr(),
                    sample.as_ptr()
                );
            }
            count
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pre_bundle_out(out: Id, lines: i64) -> i32 {
    unsafe {
        if (ARCH.on)() != 0 {
            (ARCH.recover)();
        }
        let fm = manager();
        let gpu = send!(send!(*LOAD.device, c"architecture"; Id), c"name"; Id);
        let pre = (ARCH.prefix)(gpu);
        let files = contents(fm, *ARCH.directory);
        let staged = send!(files, c"sortedArrayUsingSelector:", Id => sel_registerName(c"compare:".as_ptr()); Id);
        send!(fm, c"createDirectoryAtPath:withIntermediateDirectories:attributes:error:", Id => out, bool => true, Id => null_mut(), *mut Id => null_mut(); bool);
        let scripts = string(c"prewarm-");
        let manifest = string(c"prewarm.tsv");
        for name in objects(contents(fm, out)) {
            if prefix(name, pre)
                || prefix(name, scripts)
                || send!(name, c"isEqualToString:", Id => manifest; bool)
            {
                send!(fm, c"removeItemAtPath:error:", Id => child(out, name), *mut Id => null_mut(); bool);
            }
        }
        let mut publication = Publication::default();
        let ext = string(c".mtl4a");
        for name in objects(staged) {
            if send!(name, c"hasSuffix:", Id => ext; bool) {
                let pool = objc_autoreleasePoolPush();
                publication.copy(fm, name, pre, out);
                objc_autoreleasePoolPop(pool);
            }
        }
        let missing = publication.reconcile(out);
        if publication.files != 0 {
            let depth = if (*ARCH.depth).load(SeqCst) != 0 {
                "near=0"
            } else {
                "near=-w"
            };
            let chain = CStr::from_ptr(dm_sh_chain()).to_string_lossy();
            let header = text(&format!(
                "chain\t{chain}\ndepth\t{depth}\nlines\t{lines}\nfiles\t{}\n",
                publication.files
            ));
            let stamp = send!(header, c"stringByAppendingString:", Id => arch_os_build(); Id);
            send!(stamp, c"writeToFile:atomically:encoding:error:", Id => child(out, manifest), bool => true, usize => UTF8, *mut Id => null_mut(); bool);
        }
        log!(
            "pipeline prebuild: %d files (%.1f MB) for the app to bundle in %s",
            publication.files,
            publication.bytes as f64 / MIB,
            utf8(out)
        );
        if publication.invalid == 0 && (*ARCH.off).load(SeqCst) == 0 && missing == 0 {
            return 1;
        }
        let state = if (*ARCH.off).load(SeqCst) != 0 {
            c"stopped"
        } else {
            c"went on"
        };
        log!(
            "[RED] pipeline prebuild: the files for the app are incomplete (%d not usable, %d missing keys, capturing %s)",
            publication.invalid,
            missing,
            state.as_ptr()
        );
        2
    }
}

#[repr(C)]
struct Finish {
    state: Id,
    start: *const u64,
    counts: [*const AtomicU64; 3],
    sweep: Flag,
    capture: Flag,
    background: Flag,
    running: Flag,
    stop: Flag,
    pre_running: Flag,
    next: Flag,
    bundles: Slot,
    queue: Slot,
    trim: unsafe extern "C" fn() -> u64,
    flush: unsafe extern "C" fn(),
    prebuild: unsafe extern "C" fn(),
    quit: unsafe extern "C" fn(),
}
unsafe extern "C" {
    #[link_name = "feo_pipeline_finish"]
    static FINISH: Finish;
    fn arch_sweep();
    fn feo_warm_finish_log(state: Id, start: u64, compile_only: i32, compiler: i32, archives: i32);
    fn arch_flush_wait();
    fn dispatch_sync_f(queue: Id, context: Id, work: unsafe extern "C" fn(Id));
    fn arch_warm_bg_all(force: i32);
}
unsafe extern "C" fn barrier(_: Id) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_finish() {
    unsafe {
        let partial = (*LOAD.reset[0]).load(SeqCst) != 0 || (*LOAD.reset[1]).load(SeqCst) != 0;
        let compile = (*LOAD.compile_only).load(SeqCst);
        if !partial && FINISH.counts.iter().any(|&n| (*n).load(SeqCst) != 0) {
            (*FINISH.sweep).store(1, SeqCst);
            arch_sweep();
        }
        let archives = count(*FINISH.bundles) != 0 || (*FINISH.capture).load(SeqCst) != 0;
        feo_warm_finish_log(
            FINISH.state,
            *FINISH.start,
            compile,
            (!(*ARCH.compiler).is_null()) as i32,
            archives as i32,
        );

        // All workers have joined. Queued items keep their own shader
        // references, but failed loads must be retried by demand loading.
        objc_storeStrong(LOAD.dictionary, null_mut());
        objc_storeStrong(LOAD.loads, null_mut());
        {
            let _guard = Lock::take(LOAD.seen_lock);
            nvn_hm_clear(LOAD.seen, None);
        }
        if *LOAD.tool == 0
            && (*FINISH.background).load(SeqCst) == 0
            && (LOAD.small)(send!(*LOAD.device, c"recommendedMaxWorkingSetSize"; u64)) != 0
        {
            let trimmed = (FINISH.trim)();
            if trimmed != 0 {
                log!(
                    "pipeline prewarm: released %llu archived base pipelines after specialization (Metal's working set under 6 GB)",
                    trimmed
                );
            }
        }
        (*FINISH.running).store(0, SeqCst);
        if compile != 0 && (*FINISH.background).load(SeqCst) == 0 {
            // Compilation before frame one must publish the flushed indexes
            // before any draw can perform a lock-free lookup.
            arch_flush_wait();
            if !(*FINISH.queue).is_null() {
                dispatch_sync_f(*FINISH.queue, null_mut(), barrier);
            }
            if (*FINISH.stop).load(SeqCst) == 0 {
                arch_adopt_files(0);
            }
            arch_compat_save();
        } else {
            (FINISH.flush)();
        }
        if !(*ARCH.compiler).is_null() && *LOAD.tool == 0 && (*FINISH.stop).load(SeqCst) == 0 {
            arch_warm_bg_all(0);
        }
        let pool = objc_autoreleasePoolPush();
        (FINISH.prebuild)();
        objc_autoreleasePoolPop(pool);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_warm_stop() {
    unsafe {
        (FINISH.quit)();
        if (*FINISH.stop).swap(1, SeqCst) != 0 {
            return;
        }
        if (*FINISH.running).load(SeqCst) != 0 {
            log!(
                "pipeline prewarm stopped: the process is ending (%llu lines done)",
                (*LOAD.done).load(SeqCst) as u64
            );
        }
        if (*FINISH.pre_running).load(SeqCst) != 0 {
            log!(
                "pipeline prebuild stopped: the process is ending (%d pairs handed out)",
                (*FINISH.next).load(SeqCst)
            );
        }
    }
}
