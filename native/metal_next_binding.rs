// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Offline prebuild and Metal 4 descriptor export. The export path deliberately
//! does not claim archive keys, compile, apply live-device MRT fallbacks or
//! publish pipelines. It preserves source order for the serial script writer.
use super::*;
use std::ffi::CString;

impl TaskOps<'_> {
    unsafe fn export_compute(&self, task: &Task, output: Id) {
        unsafe {
            let cs = (self.load)(task.key, 5, task.zero, task.generation);
            let mut offsets = [0; 2];
            let n = (self.offsets)(cs, 1, offsets.as_mut_ptr());
            if cs.is_null() {
                return;
            }
            let function = (self.shader)(cs).function;
            for &off in offsets.iter().take(n as usize) {
                let fd = (self.function)(function, off as u64);
                if fd.is_null()
                    || (!send!(fd, c"isKindOfClass:", Id => class(c"MTL4LibraryFunctionDescriptor"); bool)
                        && (self.host_constants)(fd) == 0)
                {
                    continue;
                }
                let pipeline = Owned(send!(class(c"MTL4ComputePipelineDescriptor"), c"new"; Id));
                send!(pipeline.0, c"setComputeFunctionDescriptor:", Id => fd; ());
                add(output, pipeline.0);
            }
        }
    }

    unsafe fn export_mesh(&self, task: &Task, vs: Id, fs: Id, mut key: Key) -> Id {
        unsafe {
            let ts = if task.task.is_null() {
                null_mut()
            } else {
                (self.load)(task.task, 3, task.zero, task.generation)
            };
            let vertex = (self.shader)(vs);
            let fragment = (self.shader)(fs);
            let object = (self.shader)(ts);
            if vertex.stage != 4
                || vertex.mesh != 2
                || vertex.function.is_null()
                || (send!(task.fragment, c"length"; usize) != 0
                    && (fragment.stage != 1 || fragment.function.is_null()))
            {
                return null_mut();
            }
            if task.task.is_null() {
                if vertex.no_task == 0 {
                    return null_mut();
                }
            } else if object.stage != 3
                || object.mesh != 1
                || object.function.is_null()
                || vertex.no_task != 0
            {
                return null_mut();
            }
            if (self.checked)(ts, vs, fs) != 0 {
                key.checked = 255;
            }
            let desc = (self.describe)(&key, null_mut(), fs, null_mut(), 0);
            if (self.valid)(desc, null_mut(), null_mut()) == 0 {
                return null_mut();
            }
            let mut ff = send!(desc, c"fragmentFunction"; Id);
            if ff.is_null() {
                ff = (self.nop)();
            }
            (self.describe_mesh)(desc, ts, vs, ff, (self.offset)(&key, fs, 0))
        }
    }

    unsafe fn export_render(&self, task: &Task, vs: Id, fs: Id, row: &Row) -> Id {
        unsafe {
            let function = if row.specialized != 0 {
                let f = (self.specialize)(row, fs);
                if f.is_null() {
                    return null_mut();
                }
                f
            } else {
                null_mut()
            };
            let mut key = row.key;
            key.vertex = vs;
            key.fragment = fs;
            key.function = function;
            if (self.checked)(null_mut(), vs, fs) != 0 {
                key.checked = 255;
            }
            let merged = i32::from(row.merged);
            let mut desc = null_mut();
            if merged == 0 && row.specialized == 0 && (self.pull)(vs, &key) != 0 {
                desc = (self.describe_pull)(&key, vs, fs);
            }
            if desc.is_null() {
                desc = (self.describe)(&key, vs, fs, function, merged);
            }
            if (self.valid)(desc, null_mut(), null_mut()) == 0 {
                return null_mut();
            }
            let raster = send!(desc, c"isRasterizationEnabled"; bool);
            if raster {
                let label = send!(desc, c"label"; Id);
                if equal(label, task.face_label)
                    || (equal(label, task.whole_label) && (self.has_src1_mrt)(desc) != 0)
                {
                    return null_mut();
                }
            }
            let whole = (self.whole)(desc);
            (self.describe4)(
                desc,
                i32::from(raster && whole == 0),
                (self.offset)(&key, fs, merged),
            )
        }
    }
}

// The worker transfers a +1 array to the serial writer. Its elements must
// survive this per-task pool and the worker's enclosing autorelease pool.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_next_binding_descriptors(ops: &TaskOps, task: &Task) -> Id {
    let _pool = Pool::new();
    unsafe {
        let output = send!(class(c"NSMutableArray"), c"new"; Id);
        if task.kind == COMPUTE {
            ops.export_compute(task, output);
            return output;
        }
        let first = read_row(task.rows, 0);
        let load = |name, stage| (ops.load)(name, i32::from(stage), task.zero, task.generation);
        let vs = load(task.vertex, first.vertex_stage);
        let has_fragment = send!(task.fragment, c"length"; usize) != 0;
        let fs = if has_fragment {
            load(task.fragment, first.fragment_stage)
        } else {
            null_mut()
        };
        let append = |desc: Id| {
            if !desc.is_null() {
                add(output, desc);
            }
        };
        if task.kind == MESH {
            append(ops.export_mesh(task, vs, fs, first.key));
        } else if !vs.is_null() && (!has_fragment || !fs.is_null()) {
            append(ops.export_render(task, vs, fs, &first));
            for i in 1..count(task.rows) {
                append(ops.export_render(task, vs, fs, &read_row(task.rows, i)));
            }
        }
        output
    }
}

unsafe extern "C" {
    fn dm_sh_chain() -> *const c_char;
    fn arch_os_build() -> Id;
    fn arch_pkg_reset();
    fn mtl_init();
    fn pso4_init();
    fn fn_wait_ms() -> i32;
    fn setenv(key: *const c_char, value: *const c_char, overwrite: i32) -> i32;
}
unsafe extern "C-unwind" {
    fn feo_m5_export(
        tasks: Id,
        threads: i32,
        lines: i64,
        chain: Id,
        depth: Id,
        dir: Id,
        start: u64,
    ) -> i32;
}

fn now() -> u64 {
    const CLOCK_UPTIME_RAW: u32 = 8;
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_write(
    doc: Id,
    dir: Id,
    lines: i64,
    totals: *const usize,
    start: u64,
) -> i32 {
    unsafe {
        let fm = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        if !send!(fm, c"createDirectoryAtPath:withIntermediateDirectories:attributes:error:",
            Id => dir, bool => true, Id => null_mut(), *mut Id => null_mut(); bool)
        {
            dm_log(
                c"[dm] [nvn-mtl] [RED] pipeline prebuild: cannot create %s".as_ptr(),
                text(dir),
            );
            return 2;
        }
        let path = |name| send!(dir, c"stringByAppendingPathComponent:", Id => string(name); Id);
        let get = |name| send!(doc, c"objectForKeyedSubscript:", Id => string(name); Id);
        let depth = get(c"depth");
        let n = count(get(c"pipelines"));
        let mut error = null_mut();
        const SORTED_KEYS: usize = 2;
        let data = send!(class(c"NSJSONSerialization"), c"dataWithJSONObject:options:error:",
            Id => doc, usize => SORTED_KEYS, *mut Id => &mut error; Id);
        if data.is_null()
            || !send!(data, c"writeToFile:atomically:", Id => path(c"prewarm_export.json"), bool => true; bool)
        {
            let msg = if error.is_null() {
                c"write failed".as_ptr()
            } else {
                error_text(error)
            };
            dm_log(
                c"[dm] [nvn-mtl] [RED] pipeline prebuild: cannot write prewarm_export.json (%s)"
                    .as_ptr(),
                msg,
            );
            return 2;
        }
        let chain = CStr::from_ptr(dm_sh_chain()).to_string_lossy();
        let depth = text(depth);
        let depth = if depth.is_null() {
            c"(null)"
        } else {
            CStr::from_ptr(depth)
        }
        .to_string_lossy();
        let heading = CString::new(format!(
            "chain\t{chain}\ndepth\t{depth}\nlines\t{lines}\npipelines\t{n}\n"
        ))
        .unwrap();
        let stamp = append_string(string(&heading), arch_os_build());
        const UTF8: usize = 4;
        send!(stamp, c"writeToFile:atomically:encoding:error:", Id => path(c"prewarm.tsv"),
            bool => true, usize => UTF8, *mut Id => null_mut(); bool);
        let [render, mesh, compute, skipped] = *totals.cast::<[usize; 4]>();
        dm_log(c"[dm] [nvn-mtl] pipeline prebuild: exported %lu unique pipelines from %ld prewarm lines in %.1f s (%lu render, %lu mesh, %lu compute, %lu skipped)".as_ptr(),
            n, lines, now().wrapping_sub(start) as f64 / 1e9, render, mesh, compute, skipped);
        if n == 0 { 2 } else { 1 }
    }
}

// The entry point runs before the game and before any rendering threads.
// The renderer continues to own all strong slots and atomic counters.
#[repr(C)]
struct Tool<'a> {
    tool: *mut i32,
    exporting: *mut i32,
    output: *mut Id,
    compiler: *const Id,
    capture: &'a AtomicI32,
    zero: &'a AtomicI32,
    waits: &'a AtomicI32,
    plain: &'a AtomicI32,
    load_map: unsafe extern "C" fn(),
    begin: unsafe extern "C" fn(),
    end: unsafe extern "C" fn(),
    load_begin: unsafe extern "C" fn(),
    workers: unsafe extern "C" fn() -> i32,
    recover: unsafe extern "C" fn() -> i32,
    prebuild: unsafe extern "C" fn(i32, i32, u32) -> i32,
    paths: unsafe extern "C" fn(*const c_char) -> Id,
    parse: unsafe extern "C" fn(Id, *mut i64) -> Id,
    warm: unsafe extern "C" fn(Id, i32) -> i64,
    bundle: unsafe extern "C" fn(Id, i64) -> i32,
}
const _: () = assert!(size_of::<Tool>() == 19 * size_of::<Id>());

impl Tool<'_> {
    unsafe fn ready(&self) -> bool {
        unsafe { !(*self.compiler).is_null() && self.capture.load(SeqCst) != 0 }
    }

    unsafe fn export(&self, paths: Id, threads: i32, output: Id) -> i32 {
        unsafe {
            if paths.is_null() {
                dm_log(
                    c"[dm] [nvn-mtl] [RED] pipeline prebuild: export has no prewarm list".as_ptr(),
                );
                return 2;
            }
            let start = now();
            (self.load_begin)();
            let mut lines = 0;
            let tasks = (self.parse)(paths, &mut lines);
            let names = send!(paths, c"componentsJoinedByString:", Id => string(c" and "); Id);
            dm_log(c"[dm] [nvn-mtl] pipeline prebuild: exporting %ld prewarm lines of %s in %lu tasks, %d workers".as_ptr(),
                lines, text(names), count(tasks), threads);
            let depth = if self.zero.load(SeqCst) != 0 {
                c"near=0"
            } else {
                c"near=-w"
            };
            feo_m5_export(
                tasks,
                threads,
                lines,
                string(CStr::from_ptr(dm_sh_chain())),
                string(depth),
                output,
                start,
            )
        }
    }

    unsafe fn build(&self, manifest: *const c_char, threads: i32) -> i32 {
        const USER_INITIATED: u32 = 0x19;
        unsafe {
            (self.begin)();
            if (self.prebuild)(threads, 1, USER_INITIATED) < 0 {
                dm_log(c"[dm] [nvn-mtl] pipeline prebuild: no pairs to build (no archive, no shader_pairs.tsv, prebuilt.tsv says it is done, or the archive bundled with the app holds every base)".as_ptr());
            }
            let paths = (self.paths)(manifest);
            let mut lines = 0;
            if !paths.is_null() {
                if self.ready() {
                    lines = (self.warm)(paths, threads);
                } else {
                    dm_log(c"[dm] [nvn-mtl] pipeline prebuild: no Metal 4 compiler or no archive to capture into: the prewarm lists are left to the first start".as_ptr());
                }
            }
            (self.end)();
            dm_log(c"[dm] [nvn-mtl] pipeline prebuild: %d captures found another of the same shader function under way (fn_claim); %d of them waited %d ms in vain and were built without the archive".as_ptr(),
                self.waits.load(SeqCst), self.plain.load(SeqCst), fn_wait_ms());
            if (*self.output).is_null() {
                if self.ready() {
                    (self.recover)();
                }
                return 1;
            }
            if !self.ready() {
                dm_log(c"[dm] [nvn-mtl] [RED] pipeline prebuild: no Metal 4 compiler or pipeline serializer: nothing for the app".as_ptr());
                return 2;
            }
            (self.bundle)(*self.output, lines)
        }
    }
}

// Copy all strings that can outlive setenv, including the output path.
fn env(key: &CStr) -> Option<CString> {
    unsafe {
        let value = getenv(key.as_ptr());
        (!value.is_null()).then(|| CStr::from_ptr(value).to_owned())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_next_binding_tool(api: &Tool) -> i32 {
    let export = match env(c"DM_PSO_PREBUILD").as_deref() {
        Some(mode) if mode == c"export" => true,
        Some(mode) if mode == c"tool" => false,
        _ => return 0,
    };
    unsafe {
        *api.tool = 1;
        *api.exporting = i32::from(export);
        arch_pkg_reset();
        let manifest = env(c"DM_PSO_MANIFEST");
        let path = manifest.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let output = env(c"DM_PSO_PREBUILD_OUT").filter(|s| !s.is_empty());
        if export {
            if output.is_none() {
                dm_log(c"[dm] [nvn-mtl] [RED] pipeline prebuild: DM_PSO_PREBUILD=export needs DM_PSO_PREBUILD_OUT".as_ptr());
                return 2;
            }
            setenv(c"DM_PSO_ARCHIVE".as_ptr(), c"off".as_ptr(), 1);
            setenv(c"DM_PSO_BUNDLE".as_ptr(), c"off".as_ptr(), 1);
        } else if let Some(out) = &output {
            if env(c"DM_PSO_ARCHIVE")
                .as_deref()
                .is_none_or(|s| s.is_empty() || s == c"off")
            {
                dm_log(c"[dm] [nvn-mtl] [RED] pipeline prebuild: DM_PSO_PREBUILD_OUT (where the files for the app go) needs DM_PSO_ARCHIVE (the work folder of the captures)".as_ptr());
                return 2;
            }
            objc_storeStrong(api.output, string(out));
        }

        // Loading the shader map must not schedule a second prewarm job.
        setenv(c"DM_PSO_MANIFEST".as_ptr(), c"off".as_ptr(), 1);
        mtl_init();
        if export {
            (api.load_map)();
        }
        if env(c"DM_PSO_PREBUILD_DEPTH").as_deref() == Some(c"zero") {
            api.zero.store(1, SeqCst);
        }
        if export {
            pso4_init();
        }
        let mut threads = env(c"DM_PSO_PREBUILD_THREADS").map_or(0, |s| atoi(s.as_ptr()));
        if threads <= 0 {
            threads = (api.workers)();
        }
        if export {
            api.export(
                (api.paths)(path),
                threads,
                string(output.as_deref().unwrap()),
            )
        } else {
            api.build(path, threads)
        }
    }
}
