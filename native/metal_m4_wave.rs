// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Archive periods. Compilation stops only while the wave serializers hold
//! the gate. Disk publication, checking trimmed files and ledger recovery
//! run outside the gate. Only the renderer's serial archive queue owns batch.
use super::*;
use std::ffi::CString;

type Object = unsafe extern "C" fn() -> Id;
type Action = unsafe extern "C" fn(Id);
type Mark = unsafe extern "C" fn(i32);
type Method = unsafe extern "C" fn(Id) -> Id;

#[repr(C)]
struct Archive {
    epoch: *mut Id,
    queue: *const Id,
    pending: *const Id,
    dir: *const Id,
    batch: *mut Id,
    output: *const Id,
    warm_compiler: *const Id,
    compiler: *const Id,
    files: *mut Id,
    run: *const Id,
    archives: *const Id,
    ledger: *const Id,
    selected: *const *const u8,
    usage: *const c_void,
    epoch_lock: *mut u32,
    sweep_lock: *mut u32,
    ledger_lock: *mut u32,
    seq: *mut i32,
    trim: *mut i32,
    tool: *const i32,
    compact: *const i32,
    rounds: *mut i32,
    retries: *const i32,
    interval: Counter,
    warm: Counter,
    bg: Counter,
    teardown: Counter,
    scheduled: Counter,
    active: Counter,
    new: Counter,
    new_vd: Counter,
    batching: Counter,
    flushes: Counter,
    periods: Counter,
    closed: Counter,
    bad: Counter,
    compacted: Counter,
    harvests: Counter,
    lost: Counter,
    since: Total,
    deaths: Total,
    discarded: Total,
    generation: Total,
    holds: Total,
    held_ns: Total,
    clock: Clock,
    limit: Enabled,
    recent: Enabled,
    window: Enabled,
    create: Object,
    begin: Enabled,
    try_begin: Enabled,
    end: Void,
    plain_begin: Void,
    plain_end: Void,
    died: Action,
    script: unsafe extern "C" fn(Id, Id),
    period: unsafe extern "C" fn(Id, i32),
    save: Void,
    note: unsafe extern "C" fn(Id, u64),
    key_path: Method,
    write_keys: unsafe extern "C" fn(Id, Id, i32) -> i32,
    mark: Mark,
    mark_at: unsafe extern "C" fn(i32, i32),
    marker: Object,
    stamp: Object,
    left: unsafe extern "C" fn(Id, Id) -> i32,
    open: unsafe extern "C" fn(Id, *mut Id) -> Id,
    prepare: unsafe extern "C" fn(Id, *mut Id) -> i32,
    gone: Action,
    drop_names: Action,
    harvest: unsafe extern "C" fn(u64) -> isize,
    package: Enabled,
    capturing: Enabled,
    capture: unsafe extern "C" fn(Id, *mut Id, i32, *mut i32) -> Id,
    capture_cs: unsafe extern "C" fn(Id, *mut Id, *mut i32) -> Id,
}

unsafe extern "C" {
    #[link_name = "feo_m4_wave"]
    static HOST: Archive;
    fn objc_getAssociatedObject(obj: Id, key: *const c_void) -> Id;
    fn dispatch_async_f(queue: Id, ctx: Id, callback: Worker);
    fn dispatch_after_f(time: u64, queue: Id, ctx: Id, callback: Worker);
    fn dispatch_time(time: u64, delta: i64) -> u64;
    fn rename(from: Text, to: Text) -> i32;
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(s: Text) -> i32;
    fn strerror(code: i32) -> *mut c_char;
    fn arch_trim(src: Text, dst: Text) -> Text;
}

// Use the runtime-provided public ivar offsets, not a guessed NSObject
// layout. No object field is accessed across a release of the last owner.
macro_rules! field {
    ($object:expr,$name:literal,$ty:ty) => {{
        unsafe extern "C" {
            #[link_name = concat!("OBJC_IVAR_$_", $name)]
            static OFFSET: u32;
        }
        $object.byte_add(OFFSET as usize).cast::<$ty>()
    }};
}
macro_rules! value {
    ($obj:expr,$suffix:literal) => {{
        unsafe extern "C" {
            #[link_name=concat!("OBJC_IVAR_$_ArchEpoch.",$suffix)]
            static OFFSET: u32;
        }
        (*$obj.byte_add(OFFSET as usize).cast::<AtomicI32>()).load(SeqCst)
    }};
}

unsafe fn selected(a: &Archive, i: usize) -> bool {
    unsafe { (*a.selected).is_null() || *(*a.selected).add(i) != 0 }
}
unsafe fn compact_finish() {
    unsafe {
        let a = &HOST;
        let files = *a.files;
        if files.is_null() || a.compacted.load(SeqCst) == 0 {
            return;
        }
        let names = send!(class(c"NSMutableSet"),c"set";Id);
        for i in 0..count(files) {
            if selected(a, i) {
                let name = send!(at(files,i),c"lastPathComponent";Id);
                if send!(name,c"length";usize) != 0 {
                    add(names, name)
                }
            }
        }
        let bad = a.bad.load(SeqCst) != 0;
        let mut gone = 0i32;
        let run = if count(*a.run) > 0 {
            *a.run
        } else {
            *a.archives
        };
        os_unfair_lock_lock(a.sweep_lock);
        if !bad {
            for i in 0..count(files) {
                if !selected(a, i) {
                    continue;
                }
                let archive = if i < count(run) { at(run, i) } else { NIL };
                let usage = if archive.is_null() {
                    NIL
                } else {
                    objc_getAssociatedObject(archive, a.usage)
                };
                if !usage.is_null() && *field!(usage, "ArchUse.gone", i32) != 0 {
                    continue;
                }
                if !archive.is_null() {
                    (a.gone)(archive)
                }
                let path = at(files, i);
                unlink(file_name(path));
                unlink(file_name((a.key_path)(path)));
                if !usage.is_null() {
                    *field!(usage, "ArchUse.gone", i32) = 1
                }
                gone += 1;
            }
        }
        (a.drop_names)(names);
        os_unfair_lock_unlock(a.sweep_lock);
        if bad {
            note!(
                "[RED] pipeline archive: compaction left the old files (a flush failed, or a base was not captured again)"
            );
        } else {
            note!(
                "pipeline archive compacted: %d files of bases with a vertex layout gave %d bases to the files just written and were removed",
                gone,
                a.compacted.load(SeqCst)
            );
        }
        objc_storeStrong(a.files, NIL);
    }
}

unsafe fn compacting(ep: Id) -> bool {
    unsafe { *field!(ep, "ArchEpoch.compacting", i32) != 0 }
}
unsafe fn finish(ep: Id) {
    unsafe {
        let a = &HOST;
        if compacting(ep) && a.periods.fetch_sub(1, SeqCst) == 1 && a.closed.load(SeqCst) != 0 {
            compact_finish()
        }
        dispatch_group_leave(*a.pending);
    }
}

unsafe fn trim_enabled() -> bool {
    unsafe {
        let a = &HOST;
        if *a.trim < 0 {
            let setting = getenv(c"DM_PSO_ARCH_TRIM".as_ptr());
            *a.trim = i32::from(setting.is_null() || CStr::from_ptr(setting) != c"0");
            if *a.trim != 0 && (a.left)((a.marker)(), (a.stamp)()) != 0 {
                *a.trim = 0;
                note!(
                    "[RED] pipeline archive: a run ended while Metal tried a trimmed copy on this system build: new files keep their shader bitcode"
                );
            }
        }
        *a.trim != 0
    }
}
// A trim must survive both direct archive lookup and conversion through
// the plain compiler. A capture compiler must never see the trimmed file.
unsafe fn probe_trim(archive: Id, descriptor: Id) -> Option<&'static CStr> {
    unsafe {
        let a = &HOST;
        if archive.is_null() {
            return Some(c"Metal does not open the copy");
        }
        let mut functions = [NIL; 3];
        let ready = (a.prepare)(descriptor, functions.as_mut_ptr()) != 0;
        let _keep = functions.map(Owned);
        let compute = is(descriptor, c"MTL4ComputePipelineDescriptor");
        let ps = Owned(if !ready {
            NIL
        } else if compute {
            send!(archive,c"newComputePipelineStateWithDescriptor:error:",Id=>descriptor,*mut Id=>null_mut();Id)
        } else {
            send!(archive,c"newRenderPipelineStateWithDescriptor:error:",Id=>descriptor,*mut Id=>null_mut();Id)
        });
        if ps.0.is_null() {
            return Some(c"a pipeline is not found without it");
        }
        let compiler = if (*a.warm_compiler).is_null() {
            *a.compiler
        } else {
            *a.warm_compiler
        };
        if compiler.is_null() {
            return None;
        }
        let options = Owned(send!(class(c"MTL4CompilerTaskOptions"),c"new";Id));
        let archives = send!(class(c"NSArray"),c"arrayWithObject:",Id=>archive;Id);
        send!(options.0,c"setLookupArchives:",Id=>archives;());
        let mut err = NIL;
        (a.plain_begin)();
        let converted = Owned(if compute {
            send!(compiler,c"newComputePipelineStateWithDescriptor:compilerTaskOptions:error:",Id=>descriptor,Id=>options.0,*mut Id=>&mut err;Id)
        } else {
            send!(compiler,c"newRenderPipelineStateWithDescriptor:compilerTaskOptions:error:",Id=>descriptor,Id=>options.0,*mut Id=>&mut err;Id)
        });
        (a.plain_end)();
        if converted.0.is_null() {
            (a.died)(err);
            return Some(c"lookupArchives did not take a pipeline from the copy");
        }
        None
    }
}

unsafe fn trim(path: Id, probe: Id) {
    unsafe {
        if !trim_enabled() {
            return;
        }
        let a = &HOST;
        let base = send!(path,c"stringByDeletingPathExtension";Id);
        let cut = send!(base,c"stringByAppendingString:",Id=>string(c"-trim.mtl4a.tmp");Id);
        let mut why = if probe.is_null() {
            c"no pipeline to try it with".as_ptr()
        } else {
            arch_trim(file_name(path), file_name(cut))
        };
        if why.is_null() {
            (a.mark_at)(1, 1);
            let failure = probe_trim((a.open)(cut, null_mut()), probe);
            (a.mark_at)(1, 0);
            if let Some(reason) = failure {
                why = reason.as_ptr()
            } else if rename(file_name(cut), file_name(path)) != 0 {
                why = strerror(
                    std::io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or_default(),
                )
            }
            if !why.is_null() {
                unlink(file_name(cut));
            }
        }
        if !why.is_null() {
            note!(
                "pipeline archive: %s keeps its shader bitcode (%s)",
                utf8(send!(path,c"lastPathComponent";Id)),
                why
            );
        }
    }
}

struct Entry {
    ep: Id,
    path: Id,
    tmp: Id,
    script: bool,
    ok: bool,
    error: Owned,
    ns: u64,
}
unsafe extern "C" fn serialize(ctx: Id, i: usize) {
    pooled(|| unsafe {
        // dispatch_apply_f calls each index once and returns only after
        // all serializers have finished. The containing Vec is never resized.
        let entry = &mut *ctx.cast::<Entry>().add(i);
        let start = (HOST.clock)();
        let writer = *field!(entry.ep, "ArchEpoch.ser", Id);
        if entry.script {
            (HOST.script)(writer, entry.path)
        }
        let url = send!(class(c"NSURL"),c"fileURLWithPath:",Id=>entry.tmp;Id);
        let mut err = NIL;
        entry.ok =
            send!(writer,c"serializeAsArchiveAndFlushToURL:error:",Id=>url,*mut Id=>&mut err;bool);
        entry.error = Owned(objc_retain(err));
        entry.ns = (HOST.clock)().wrapping_sub(start);
    })
}

unsafe fn stale(ep: Id, deaths: u64) -> bool {
    unsafe { value!(ep, "crashed") != 0 || *field!(ep, "ArchEpoch.deaths", u64) != deaths }
}
unsafe fn account(ep: Id, n: i32, vd: i32) {
    unsafe {
        objc_storeStrong(field!(ep, "ArchEpoch.ser", Id), NIL);
        HOST.new.fetch_sub(n, SeqCst);
        HOST.new_vd.fetch_sub(vd, SeqCst);
    }
}

#[derive(Default)]
struct Wave {
    files: i32,
    bytes: u64,
    pipelines: i32,
}
impl Wave {
    unsafe fn publish(&mut self, entry: &Entry, manager: Id) {
        unsafe {
            let a = &HOST;
            let ep = entry.ep;
            let n = value!(ep, "n");
            let cs = value!(ep, "cs");
            let ms = value!(ep, "ms");
            account(ep, n, value!(ep, "vd"));
            // Publish the sidecar first. A sidecar without an archive is
            // swept at next open. A failed index must invalidate the stamp.
            let kp = (a.key_path)(entry.path);
            let keyed = entry.ok
                && (a.write_keys)(
                    kp,
                    *field!(ep, "ArchEpoch.keys", Id),
                    i32::from(value!(ep, "unkeyed") == 0),
                ) != 0;
            let ok = entry.ok && rename(file_name(entry.tmp), file_name(entry.path)) == 0;
            if !ok && keyed {
                unlink(file_name(kp));
            }
            if !ok || !keyed {
                a.discarded.fetch_add(1, SeqCst);
            }
            (a.period)(ep, i32::from(ok && keyed));
            if !ok {
                let err = entry.error.0;
                note!(
                    "[RED] pipeline archive: writing %s failed%s%s",
                    utf8(entry.path),
                    if err.is_null() { c"" } else { c": " }.as_ptr(),
                    if err.is_null() {
                        c"".as_ptr()
                    } else {
                        error_text(err)
                    }
                );
                unlink(file_name(entry.tmp));
                if compacting(ep) {
                    a.bad.store(1, SeqCst)
                }
                return;
            }
            pooled(|| trim(entry.path, *field!(ep, "ArchEpoch.probe", Id)));
            let attr = send!(manager,c"attributesOfItemAtPath:error:",Id=>entry.path,*mut Id=>null_mut();Id);
            let size = send!(attr,c"fileSize";u64);
            let name = send!(entry.path,c"lastPathComponent";Id);
            if keyed {
                (a.note)(name, size)
            }
            self.files += 1;
            self.bytes += size;
            self.pipelines += n;
            let compute = CString::new(if cs != 0 {
                format!(" and {cs} compute pipelines")
            } else {
                String::new()
            })
            .unwrap();
            let mesh = CString::new(if ms != 0 {
                format!(" and {ms} task / mesh pipelines")
            } else {
                String::new()
            })
            .unwrap();
            note!(
                "pipeline archive: %d new pipeline bases%s%s written to %s (%.1f MB, %.0f ms; compiles held back by the writes so far: %llu, %.0f ms in all)",
                n - cs - ms,
                compute.as_ptr(),
                mesh.as_ptr(),
                utf8(name),
                size as f64 / 1048576.0,
                entry.ns as f64 / 1e6,
                a.holds.load(SeqCst),
                a.held_ns.load(SeqCst) as f64 / 1e6
            );
        }
    }
}
unsafe fn write_batch(held: bool) {
    unsafe {
        let a = &HOST;
        let batch = Owned(send!(*a.batch,c"copy";Id));
        send!(*a.batch,c"removeAllObjects";());
        let mut live = Vec::with_capacity(count(batch.0));
        for i in 0..count(batch.0) {
            let ep = at(batch.0, i);
            if value!(ep, "n") == 0 {
                finish(ep)
            } else {
                live.push(ep)
            }
        }
        if live.is_empty() {
            if held {
                (a.end)()
            }
            return;
        }
        let plain = if held { 0 } else { (a.begin)() };
        let deaths = a.deaths.load(SeqCst);
        live.retain(|&ep|{
            let crashed=stale(ep,deaths);
            if !crashed && plain==0{return true}
            let n=value!(ep,"n");let cs=value!(ep,"cs");let ms=value!(ep,"ms");
            objc_storeStrong(field!(ep,"ArchEpoch.ser",Id),NIL);
            a.discarded.fetch_add(1,SeqCst);
            (a.period)(ep,0);
            a.new.fetch_sub(n,SeqCst);a.new_vd.fetch_sub(value!(ep,"vd"),SeqCst);
            if compacting(ep){a.bad.store(1,SeqCst)}
            if crashed{
                note!("[RED] pipeline archive: a flush period the compiler service died in is not written (%d pipelines: %d bases, %d compute, %d task / mesh); they are captured again at a later start",n,n-cs-ms,cs,ms);
            }else{
                note!("pipeline archive: a flush period with %d unfinished plain compiles is not written (%d pipelines); their errors are not known yet, the pipelines are captured again at a later start",plain,n);
            }
            finish(ep);
            false
        });
        if live.is_empty() {
            (a.end)();
            return;
        }
        let manager = send!(class(c"NSFileManager"),c"defaultManager";Id);
        send!(manager,c"createDirectoryAtPath:withIntermediateDirectories:attributes:error:",Id=>*a.dir,bool=>true,Id=>NIL,*mut Id=>null_mut();bool);
        let mut jobs = Vec::with_capacity(live.len());
        let mut compact = false;
        let script = !(*a.output).is_null();
        for ep in live {
            let seq = *a.seq;
            *a.seq += 1;
            let name = if value!(ep, "vd") != 0 || value!(ep, "cs") != 0 {
                format!("{seq:05}-{}.mtl4a", value!(ep, "n"))
            } else {
                format!("p{seq:05}.mtl4a")
            };
            let path = child(*a.dir, ns(&name));
            let tmp = send!(path,c"stringByAppendingString:",Id=>string(c".tmp");Id);
            compact |= compacting(ep);
            jobs.push(Entry {
                ep,
                path,
                tmp,
                script,
                ok: false,
                error: Owned(NIL),
                ns: 0,
            });
        }
        let start = (a.clock)();
        if compact {
            (a.mark)(1)
        }
        let ctx = jobs.as_mut_ptr().cast();
        if jobs.len() == 1 {
            serialize(ctx, 0)
        } else {
            dispatch_apply_f(
                jobs.len(),
                dispatch_get_global_queue(USER_INITIATED, 0),
                ctx,
                serialize,
            )
        }
        if compact {
            (a.mark)(0)
        }
        (a.end)();
        let elapsed = (a.clock)().wrapping_sub(start);
        let mut wave = Wave::default();
        for e in &jobs {
            wave.publish(e, manager)
        }
        if wave.files != 0 {
            (a.save)()
        }
        for e in &jobs {
            finish(e.ep)
        }
        if jobs.len() > 1 && wave.files != 0 {
            note!(
                "pipeline archive: wave of %d/%lu files (%d pipelines, %.1f MB) serialized in parallel in %.0f ms",
                wave.files,
                jobs.len(),
                wave.pipelines,
                wave.bytes as f64 / 1048576.0,
                elapsed as f64 / 1e6
            );
        }
    }
}

struct Pending {
    epoch: Owned,
    batchable: bool,
    generation: u64,
}
unsafe fn queue_epoch(ep: Id) {
    unsafe {
        objc_storeStrong(field!(ep, "ArchEpoch.comp", Id), NIL);
        if (*HOST.batch).is_null() {
            objc_storeStrong(HOST.batch, send!(class(c"NSMutableArray"),c"array";Id))
        }
        add(*HOST.batch, ep);
    }
}
unsafe extern "C" fn drained(ctx: Id) {
    let job = unsafe { Box::from_raw(ctx.cast::<Pending>()) };
    pooled(|| unsafe {
        let a = &HOST;
        let ep = job.epoch.0;
        queue_epoch(ep);
        let outdated = stale(ep, a.deaths.load(SeqCst)) || value!(ep, "failed") != 0;
        let hold = job.batchable
            && !outdated
            && value!(ep, "n") > 0
            && a.batching.load(SeqCst) > 0
            && (a.limit)() > 1
            && a.generation.load(SeqCst) == job.generation
            && (count(*a.batch) as i32) < (a.limit)();
        if !hold {
            write_batch(false)
        }
    });
}
unsafe extern "C" fn write_pending(_: Id) {
    pooled(|| unsafe { write_batch(false) })
}
unsafe fn drain() {
    unsafe {
        HOST.generation.fetch_add(1, SeqCst);
        if !(*HOST.queue).is_null() {
            dispatch_async_f(*HOST.queue, NIL, write_pending)
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_batch(begin: i32) {
    unsafe {
        if begin != 0 {
            HOST.batching.fetch_add(1, SeqCst);
        } else if HOST.batching.fetch_sub(1, SeqCst) == 1 {
            drain()
        }
    }
}

fn warm_deadline(ms: i32, flushes: i32) -> u64 {
    ((ms as u64) << flushes.min(4)).wrapping_mul(1_000_000)
}
unsafe fn warm_due() -> bool {
    unsafe {
        let a = &HOST;
        let mut ms = a.interval.load(SeqCst);
        if ms < 0 {
            let e = getenv(c"DM_PSO_ARCH_WARM_FLUSH_MS".as_ptr());
            ms = if e.is_null() || *e == 0 {
                60000
            } else {
                atoi(e).max(0)
            };
            a.interval.store(ms, SeqCst);
        }
        ms != 0
            && *a.compact == 0
            && a.bg.load(SeqCst) != 0
            && (a.clock)().wrapping_sub(a.since.load(SeqCst))
                >= warm_deadline(ms, a.flushes.load(SeqCst))
    }
}

#[derive(Copy, Clone, PartialEq)]
enum Flush {
    Normal,
    Now,
    Timer,
    Full,
}
unsafe fn needed(ep: Id, only: Id, active: i32) -> bool {
    unsafe {
        (only.is_null() || only == ep)
            && (value!(ep, "n") != 0 || active != 0 || stale(ep, HOST.deaths.load(SeqCst)))
    }
}
unsafe extern "C" fn close_empty(_: Id) {
    unsafe {
        if HOST.periods.load(SeqCst) == 0 {
            compact_finish()
        }
    }
}

// Return true when a windowed timer must try again. Creating the next
// compiler may block, so never hold the period lock across an allocation.
// Recheck after reacquiring the lock against a competing handover.
unsafe fn hand_over(only: Id, mode: Flush) -> bool {
    unsafe {
        let a = &HOST;
        let batchable = mode == Flush::Full;
        if mode == Flush::Timer && (*a.tool != 0 || a.batching.load(SeqCst) > 0) {
            return false;
        }
        if a.active.load(SeqCst) == 0 {
            return false;
        }
        let warm = only.is_null() && mode != Flush::Now && a.warm.load(SeqCst) != 0;
        if warm && !warm_due() {
            return false;
        }
        let windowed = mode == Flush::Timer && (a.window)() != 0;
        if windowed && (a.recent)() != 0 {
            return true;
        }
        os_unfair_lock_lock(a.epoch_lock);
        let ep = *a.epoch;
        let active = value!(ep, "active");
        let any = needed(ep, only, active);
        os_unfair_lock_unlock(a.epoch_lock);
        if windowed && active != 0 {
            return true;
        }
        if !any {
            if !batchable && !windowed {
                drain()
            }
            if only.is_null()
                && *a.compact != 0
                && a.compacted.load(SeqCst) != 0
                && a.warm.load(SeqCst) == 0
                && a.harvests.load(SeqCst) == 0
                && a.closed.swap(1, SeqCst) == 0
            {
                dispatch_async_f(*a.queue, NIL, close_empty);
            }
            return false;
        }
        let next = (a.create)();
        if next.is_null() {
            note!(
                "[RED] pipeline archive: Metal made no compiler for a new flush period: the captures go on into the current one"
            );
            return false;
        }
        if windowed && (a.try_begin)() == 0 {
            return true;
        }
        os_unfair_lock_lock(a.epoch_lock);
        let old = Owned(objc_retain(*a.epoch));
        if !needed(old.0, only, value!(old.0, "active")) {
            os_unfair_lock_unlock(a.epoch_lock);
            if windowed {
                (a.end)()
            } else if !batchable {
                drain()
            }
            return false;
        }
        objc_storeStrong(a.epoch, next);
        a.since.store((a.clock)(), SeqCst);
        let generation = a.generation.load(SeqCst);
        if warm {
            a.flushes.fetch_add(1, SeqCst);
        }
        if *a.compact != 0 && a.compacted.load(SeqCst) != 0 && a.closed.load(SeqCst) == 0 {
            *field!(old.0, "ArchEpoch.compacting", i32) = 1;
            a.periods.fetch_add(1, SeqCst);
            if a.warm.load(SeqCst) == 0 && a.harvests.load(SeqCst) == 0 {
                a.closed.store(1, SeqCst)
            }
        }
        dispatch_group_enter(*a.pending);
        os_unfair_lock_unlock(a.epoch_lock);
        if !batchable && !windowed {
            a.generation.fetch_add(1, SeqCst);
        }
        if windowed {
            pooled(|| {
                queue_epoch(old.0);
                write_batch(true)
            });
        } else {
            let busy = *field!(old.0, "ArchEpoch.busy", Id);
            let job = Box::new(Pending {
                epoch: old,
                batchable,
                generation,
            });
            dispatch_group_notify_f(busy, *a.queue, Box::into_raw(job).cast(), drained);
            if mode == Flush::Now {
                drain()
            }
        }
        false
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_flush(only: Id, full: i32) {
    unsafe {
        hand_over(
            only,
            if full != 0 {
                Flush::Full
            } else {
                Flush::Normal
            },
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_arch_save(wait_ms: i32, ending: i32) {
    unsafe {
        let a = &HOST;
        (a.save)();
        if a.active.load(SeqCst) == 0 {
            return;
        }
        let start = (a.clock)();
        let until = dispatch_time(0, i64::from(wait_ms) * 1_000_000);
        let mut late = wait_ms > 0 && (a.harvest)(until) != 0;
        let n = a.new.load(SeqCst);
        hand_over(NIL, Flush::Now);
        if wait_ms == 0 && ending == 0 {
            return;
        }
        if n != 0 && wait_ms > 0 {
            note!(
                "pipeline archive at exit: writing %d pipelines (up to %d ms)",
                n,
                wait_ms
            );
        }
        late |= wait_ms > 0 && dispatch_group_wait(*a.pending, until) != 0;
        if ending != 0 {
            (a.mark)(-1)
        }
        (a.save)();
        if n != 0 || late {
            note!(
                "pipeline archive at exit: %d pipelines not written yet, %s (%d left, %.0f ms)",
                n,
                if late {
                    c"not all written in time: those left are built again at the next start"
                } else if wait_ms == 0 {
                    c"not waited for"
                } else {
                    c"written"
                }
                .as_ptr(),
                a.new.load(SeqCst),
                (a.clock)().wrapping_sub(start) as f64 / 1e6
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_flush_wait() {
    unsafe {
        (HOST.harvest)(u64::MAX);
        hand_over(NIL, Flush::Normal);
        drain();
        if !(*HOST.pending).is_null() {
            dispatch_group_wait(*HOST.pending, u64::MAX);
        }
    }
}

// Only a timer scheduled on the still-current queue can clear its flag.
// dispatch_after_f keeps that queue alive through the callback.
unsafe extern "C" fn timer(queue: Id) {
    unsafe {
        let a = &HOST;
        if *a.queue != queue || a.teardown.load(SeqCst) != 0 {
            return;
        }
        a.scheduled.store(0, SeqCst);
        let deferred = hand_over(NIL, Flush::Timer);
        if (deferred || (a.warm.load(SeqCst) != 0 && a.bg.load(SeqCst) != 0))
            && a.new.load(SeqCst) > 0
            && a.teardown.load(SeqCst) == 0
        {
            feo_m4_note_new()
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_note_new() {
    unsafe {
        let a = &HOST;
        let queue = *a.queue;
        if queue.is_null() || a.teardown.load(SeqCst) != 0 || a.scheduled.swap(1, SeqCst) != 0 {
            return;
        }
        dispatch_after_f(dispatch_time(0, 10_000_000_000), queue, queue, timer);
    }
}

const PENDING: i32 = 0;
const WRITTEN: i32 = 1;
const BUILDABLE: i32 = 2;
const UNCONFIRMED: i32 = 3;
const REJECTED: i32 = 4;

// Only one pending capture may own an item at a time. Snapshot the
// descriptor under the package lock, then compile outside it.
unsafe fn retry(item: Id, expected: i32) -> bool {
    unsafe {
        let a = &HOST;
        os_unfair_lock_lock(a.ledger_lock);
        let state = field!(item, "ArchPkgItem.state", i32);
        let tries = field!(item, "ArchPkgItem.retries", i32);
        let d = *field!(item, "ArchPkgItem.desc", Id);
        if *state != expected || d.is_null() || *tries >= *a.retries {
            os_unfair_lock_unlock(a.ledger_lock);
            return false;
        }
        *tries += 1;
        *state = PENDING;
        let d = Owned(objc_retain(d));
        let compute = *field!(item, "ArchPkgItem.compute", i32) != 0;
        let vd = *field!(item, "ArchPkgItem.vd", i32);
        os_unfair_lock_unlock(a.ledger_lock);
        pooled(|| {
            let mut e = NIL;
            let mut captured = 0;
            if compute {
                (a.capture_cs)(d.0, &mut e, &mut captured);
            } else {
                (a.capture)(d.0, &mut e, vd, &mut captured);
            }
        });
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_recover() -> i32 {
    unsafe {
        let a = &HOST;
        if (a.package)() == 0 {
            return 0;
        }
        arch_flush_wait();
        let mut rounds = 0;
        while (a.capturing)() != 0 {
            let mut buildable = Vec::new();
            let mut unconfirmed = Vec::new();
            os_unfair_lock_lock(a.ledger_lock);
            let items = Owned(objc_retain(send!(*a.ledger,c"allValues";Id)));
            for i in 0..count(items.0) {
                let item = at(items.0, i);
                if (*field!(item, "ArchPkgItem.desc", Id)).is_null()
                    || *field!(item, "ArchPkgItem.retries", i32) >= *a.retries
                {
                    continue;
                }
                match *field!(item, "ArchPkgItem.state", i32) {
                    BUILDABLE => buildable.push(item),
                    UNCONFIRMED => unconfirmed.push(item),
                    _ => {}
                }
            }
            os_unfair_lock_unlock(a.ledger_lock);
            if buildable.is_empty() && unconfirmed.is_empty() {
                break;
            }
            rounds += 1;
            note!(
                "pipeline prebuild: recovery round %d/%d (%lu known-buildable, %lu unconfirmed compiler-death captures)",
                rounds,
                *a.retries,
                buildable.len(),
                unconfirmed.len()
            );
            if !buildable.is_empty() {
                for item in buildable {
                    if (a.capturing)() == 0 {
                        break;
                    }
                    retry(item, BUILDABLE);
                }
                arch_flush_wait();
            }
            // One period per unconfirmed item, so a deterministic compiler
            // death cannot discard another pipeline's successful capture.
            for item in unconfirmed {
                if (a.capturing)() == 0 {
                    break;
                }
                if retry(item, UNCONFIRMED) {
                    arch_flush_wait()
                }
            }
        }
        *a.rounds += rounds;
        let mut missing = a.lost.load(SeqCst);
        os_unfair_lock_lock(a.ledger_lock);
        let items = send!(*a.ledger,c"allValues";Id);
        for i in 0..count(items) {
            if !matches!(
                *field!(at(items, i), "ArchPkgItem.state", i32),
                WRITTEN | REJECTED
            ) {
                missing += 1
            }
        }
        os_unfair_lock_unlock(a.ledger_lock);
        missing
    }
}
