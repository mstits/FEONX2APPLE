// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Resolve Metal 4 library and specialized functions in descriptor order.
//! Parallel workers only create descriptors. One writer assigns labels
//! and deduplicates after the dispatch barrier, independent of job order.
use super::*;
use std::{
    ffi::CString,
    sync::atomic::{AtomicUsize, Ordering},
};

unsafe extern "C-unwind" {
    fn feo_late_export(ctx: Id, d: Id, kind: i32) -> Id;
    fn feo_m5_library(lib: Id, path: i32) -> Id;
    fn feo_m5_constants(values: Id) -> Id;
    fn feo_m5_digest(bytes: Id) -> Id;
    fn feo_m5_archive_key(d: Id, fallback: i32) -> u64;
    fn feo_m5_descriptors(task: Id) -> Id;
    fn feo_m5_loaded();
    fn feo_m5_write(doc: Id, dir: Id, lines: i64, stats: *const usize, start: u64) -> i32;
}
unsafe extern "C" {
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_apply_f(n: usize, queue: Id, ctx: Id, work: unsafe extern "C" fn(Id, usize));
}

fn number(value: i64) -> Id {
    send!(class!(c"NSNumber"),c"numberWithLongLong:",i64=>value;Id)
}
fn append(a: Id, b: Id) -> Id {
    send!(a,c"stringByAppendingString:",Id=>b;Id)
}
fn put(dict: Id, key: Name, value: Id) {
    let k = string(key);
    send!(dict,c"setObject:forKey:",Id=>value,Id=>k;());
}
fn fields(items: &[(Name, Id)]) -> Id {
    let obj = send!(class!(c"NSMutableDictionary"),c"dictionary";Id);
    for &(key, value) in items {
        put(obj, key, value);
    }
    obj
}
fn canonical(value: Id) -> Option<Id> {
    // NSJSONWritingSortedKeys gives the exact spelling the archive uses.
    let data = send!(class!(c"NSJSONSerialization"),c"dataWithJSONObject:options:error:",Id=>value,usize=>2,*mut Id=>null_mut();Id);
    (!data.is_null()).then(|| unsafe { feo_m5_digest(data) })
}
fn hex(value: u64) -> Id {
    if value == 0 {
        return string(c"");
    }
    string(&CString::new(format!("{value:016x}")).unwrap())
}
struct Table {
    seen: Id,
    rows: Id,
}
impl Table {
    fn new() -> Self {
        Self {
            seen: send!(class!(c"NSMutableSet"),c"set";Id),
            rows: array(),
        }
    }
    fn insert(&self, key: Id, entry: impl FnOnce() -> Id) -> bool {
        if send!(self.seen,c"containsObject:",Id=>key;bool) {
            return false;
        }
        add(self.seen, key);
        add(self.rows, entry());
        true
    }
}

struct Script {
    libs: Table,
    functions: Table,
    specialized: Table,
    pipelines: Table,
    counts: [usize; 4],
}
impl Script {
    fn new() -> Self {
        Self {
            libs: Table::new(),
            functions: Table::new(),
            specialized: Table::new(),
            pipelines: Table::new(),
            counts: [0; 4],
        }
    }

    fn library(&self, fd: Id) -> Option<Id> {
        let lib = send!(fd,c"library";Id);
        if lib.is_null() {
            return None;
        }
        let sha = unsafe { feo_m5_library(lib, 0) };
        let name = send!(fd,c"name";Id);
        if sha.is_null() || length(name) == 0 {
            return None;
        }
        self.libs.insert(sha, || {
            let mut path = unsafe { feo_m5_library(lib, 1) };
            if path.is_null() {
                path = append(
                    string(c"_Path_not_available_for_lib_from_data_with_UUID_"),
                    sha,
                );
            }
            fields(&[(c"label", sha), (c"path", path)])
        });
        let label = append(append(sha, string(c".")), name);
        self.functions.insert(label, || {
            fields(&[(c"label", label), (c"library", sha), (c"name", name)])
        });
        Some(label)
    }

    fn specialization(&self, fd: Id) -> Option<Id> {
        let base = self.function(send!(fd,c"functionDescriptor";Id))?;
        let values = send!(fd,c"constantValues";Id);
        let constants = unsafe { feo_m5_constants(values) };
        if constants.is_null() {
            return None;
        }
        let keys = send!(constants,c"allKeys";Id);
        let compare = selector!(c"compare:");
        let sorted = send!(keys,c"sortedArrayUsingSelector:",Id=>compare;Id);
        let cvals = array();
        for key in entries(sorted) {
            let tv = send!(constants,c"objectForKey:",Id=>key;Id);
            let row = fields(&[
                (c"id_type", string(c"FunctionConstantIndex")),
                (c"id", fields(&[(c"data", key)])),
                (c"value_type", at(tv, 0)),
                (c"value", fields(&[(c"data", at(tv, 1))])),
            ]);
            add(cvals, row);
        }
        let spec = fields(&[(c"function_descriptor", base), (c"constant_values", cvals)]);
        let name = send!(fd,c"specializedName";Id);
        if length(name) > 0 {
            put(spec, c"specialized_name", name);
        }
        let label = append(string(c"S"), canonical(spec)?);
        self.specialized.insert(label, || {
            put(spec, c"label", label);
            spec
        });
        Some(label)
    }

    fn function(&self, fd: Id) -> Option<Id> {
        let lib = class!(c"MTL4LibraryFunctionDescriptor");
        let spec = class!(c"MTL4SpecializedFunctionDescriptor");
        let label = if send!(fd,c"isKindOfClass:",Id=>lib;bool) {
            self.library(fd)?
        } else if send!(fd,c"isKindOfClass:",Id=>spec;bool) {
            self.specialization(fd)?
        } else {
            return None;
        };
        Some(append(string(c"fnd:"), label))
    }

    fn pipeline(&mut self, d: Id) -> Option<()> {
        let _pool = Pool::new();
        let types = [
            (
                class!(c"MTL4RenderPipelineDescriptor"),
                c"render_pipeline_descriptors",
            ),
            (
                class!(c"MTL4MeshRenderPipelineDescriptor"),
                c"mesh_render_pipeline_descriptors",
            ),
            (
                class!(c"MTL4ComputePipelineDescriptor"),
                c"compute_pipeline_descriptors",
            ),
        ];
        let index = types
            .iter()
            .position(|&(ty, _)| send!(d,c"isKindOfClass:",Id=>ty;bool))?;
        let kind = string(types[index].1);
        let desc = Owned(unsafe {
            feo_late_export(std::ptr::from_ref(self).cast_mut().cast(), d, index as i32)
        });
        if desc.0.is_null() {
            return None;
        }
        let key = unsafe { feo_m5_archive_key(d, 0) };
        let key_hex = hex(key);
        let dedup = if key != 0 {
            append(append(kind, string(c":")), key_hex)
        } else {
            append(append(kind, string(c":u:")), canonical(desc.0)?)
        };
        if self.pipelines.insert(dedup, || {
            let row = fields(&[(c"kind", kind), (c"key", key_hex), (c"desc", desc.0)]);
            let fallback = unsafe { feo_m5_archive_key(d, 1) };
            if fallback != 0 {
                put(row, c"sparse_fallback_key", hex(fallback));
            }
            row
        }) {
            self.counts[index] += 1;
        }
        Some(())
    }
    fn document(&self, lines: i64, chain: Id, depth: Id) -> Id {
        let functions = fields(&[(c"library_function_descriptors", self.functions.rows)]);
        if send!(self.specialized.rows,c"count";usize) != 0 {
            put(
                functions,
                c"specialized_function_descriptors",
                self.specialized.rows,
            );
        }
        fields(&[
            (c"format", number(1)),
            (c"chain", chain),
            (c"depth", depth),
            (c"lines", number(lines)),
            (c"libraries", self.libs.rows),
            (c"function_descriptors", functions),
            (c"pipelines", self.pipelines.rows),
        ])
    }
}

// The existing Rust descriptor projector consumes a +1 function reference.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_late_export_function(ctx: Id, fd: Id) -> Id {
    let script = unsafe { &*ctx.cast::<Script>() };
    script
        .function(fd)
        .map_or(null_mut(), |name| Owned::retain(name).into_raw())
}

struct Jobs {
    tasks: Id,
    next: AtomicUsize,
    slots: *mut Id,
    count: usize,
}

unsafe extern "C" fn worker(context: Id, _: usize) {
    let jobs = unsafe { &*context.cast::<Jobs>() };
    loop {
        let i = jobs.next.fetch_add(1, Ordering::Relaxed);
        if i >= jobs.count {
            break;
        }
        let _pool = Pool::new();
        // fetch_add hands each thread a distinct slot. The caller reads
        // these only after dispatch_apply_f has joined all workers.
        unsafe {
            jobs.slots
                .add(i)
                .write(feo_m5_descriptors(at(jobs.tasks, i)))
        };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_export(
    tasks: Id,
    threads: i32,
    lines: i64,
    chain: Id,
    depth: Id,
    dir: Id,
    start: u64,
) -> i32 {
    let count = send!(tasks,c"count";usize);
    let mut slots = Vec::<Id>::new();
    if slots.try_reserve_exact(count).is_err() {
        return 2;
    }
    slots.resize(count, null_mut());
    let mut jobs = Jobs {
        tasks,
        next: AtomicUsize::new(0),
        slots: slots.as_mut_ptr(),
        count,
    };
    if count != 0 {
        // QOS_CLASS_USER_INITIATED, as for synchronous prebuild.
        unsafe {
            dispatch_apply_f(
                count.min(threads.max(1) as usize),
                dispatch_get_global_queue(0x19, 0),
                std::ptr::from_mut(&mut jobs).cast(),
                worker,
            );
        }
    }
    unsafe { feo_m5_loaded() };
    let script_pool = Pool::new();
    let mut script = Script::new();
    for slot in slots {
        let descriptors = Owned(slot);
        for d in entries(descriptors.0) {
            if script.pipeline(d).is_none() {
                script.counts[3] += 1;
            }
        }
    }
    let result = unsafe {
        feo_m5_write(
            script.document(lines, chain, depth),
            dir,
            lines,
            script.counts.as_ptr(),
            start,
        )
    };
    drop(script_pool);
    result
}
