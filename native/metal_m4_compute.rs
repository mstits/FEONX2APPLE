// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Compute pipelines, serial archive harvest and visible-function tables.
use super::*;
use std::{cell::UnsafeCell, sync::atomic::Ordering::Relaxed};

unsafe extern "C" {
    static NSLocalizedDescriptionKey: Id;
    fn objc_sync_enter(lock: Id) -> i32;
    fn objc_sync_exit(lock: Id) -> i32;
}
const SPARSE: u64 = 8;
type Specialize = unsafe extern "C" fn(Id, u64, u32) -> Id;
type Capture = unsafe extern "C" fn(Id, *mut Id, *mut i32) -> Id;

#[repr(C)]
struct Host {
    archived: Total,
    run: Total,
    built: Total,
    lookup_ns: Total,
    build_ns: Total,
    warm: Counter,
    teardown: Counter,
    bad: Counter,
    harvests: Counter,
    compacted: Counter,
    wide: Counter,
    compact: *const i32,
    tool: *const i32,
    compiler: *const Id,
    bundles: *const Id,
    device: *const Id,
    clock: Clock,
    init: Void,
    descriptor: Specialize,
    specialize: Specialize,
    lookup: unsafe extern "C" fn(Id, i32, *mut i32, *mut i32, *mut Id) -> Id,
    unindexed: unsafe extern "C" fn(Id) -> Id,
    fallback: unsafe extern "C" fn(Id) -> Id,
    capture: Capture,
    capture_render: unsafe extern "C" fn(Id, *mut Id, i32, *mut i32) -> Id,
    capturing: Enabled,
    note_new: Void,
    flush: unsafe extern "C" fn(Id),
    group: unsafe extern "C" fn() -> Id,
    queue: unsafe extern "C" fn() -> Id,
    sparse: unsafe extern "C" fn(Id) -> i32,
    known_bad: unsafe extern "C" fn(Id, Id, Id) -> i32,
    mark_bad: unsafe extern "C" fn(Id, Id, Id),
    died: unsafe extern "C" fn(Id) -> i32,
    compile: unsafe extern "C" fn(Id, *mut Id) -> Id,
    fn_dev: unsafe extern "C" fn(Id) -> Id,
    residency: unsafe extern "C" fn(Id),
    constants: Constants,
}

struct Harvest {
    host: &'static Host,
    descriptor: Owned,
    compact: bool,
}

unsafe extern "C" fn harvest(ctx: Id) {
    let job = unsafe { Box::from_raw(ctx.cast::<Harvest>()) };
    let h = job.host;
    if h.teardown.load(SeqCst) != 0 {
        return;
    }
    pooled(|| unsafe {
        let d = job.descriptor.0;
        let mut error = NIL;
        let mut captured = 0;
        let compute = is(d, c"MTL4ComputePipelineDescriptor");
        let ps = if compute {
            (h.capture)(d, &mut error, &mut captured)
        } else {
            (h.capture_render)(d, &mut error, 0, &mut captured)
        };
        if captured != 0 {
            if job.compact {
                h.compacted.fetch_add(1, SeqCst);
            }
            (h.note_new)();
        } else if job.compact {
            h.bad.store(1, SeqCst)
        }
        if ps.is_null() {
            let mut fd = if compute {
                send!(d,c"computeFunctionDescriptor";Id)
            } else {
                send!(d,c"meshFunctionDescriptor";Id)
            };
            if is(fd, c"MTL4SpecializedFunctionDescriptor") {
                fd = send!(fd,c"functionDescriptor";Id)
            }
            let name = if is(fd, c"MTL4LibraryFunctionDescriptor") {
                utf8(send!(fd,c"name";Id))
            } else {
                c"(unnamed)".as_ptr()
            };
            note!(
                "[RED] %s pipeline %s: the Metal 4 compiler refused it (%s): not kept in the pipeline archive",
                if compute { c"compute" } else { c"task / mesh" }.as_ptr(),
                name,
                if error.is_null() {
                    c"no error given".as_ptr()
                } else {
                    error_text(error)
                }
            );
        }
        if job.compact && h.harvests.fetch_sub(1, SeqCst) == 1 && h.warm.load(SeqCst) == 0 {
            (h.flush)(NIL)
        }
    });
}

impl Host {
    unsafe fn enqueue(&'static self, d: Id, compact: bool) {
        if d.is_null() || self.teardown.load(SeqCst) != 0 {
            return;
        }
        unsafe {
            if (self.capturing)() == 0 {
                if compact {
                    self.bad.store(1, SeqCst)
                }
                return;
            }
            if compact {
                self.harvests.fetch_add(1, SeqCst);
            }
            let queue = (self.queue)();
            if self.teardown.load(SeqCst) != 0 {
                return;
            }
            let job = Box::new(Harvest {
                host: self,
                descriptor: Owned(objc_retain(d)),
                compact,
            });
            dispatch_group_async_f((self.group)(), queue, Box::into_raw(job).cast(), harvest);
        }
    }
    unsafe fn host_constants(&self, fd: Id) -> bool {
        unsafe {
            if !is(fd, c"MTL4SpecializedFunctionDescriptor") {
                return false;
            }
            let ld = send!(fd,c"functionDescriptor";Id);
            if !is(ld, c"MTL4LibraryFunctionDescriptor") {
                return false;
            }
            let lib = send!(ld,c"library";Id);
            let function = Owned(send!(lib,c"newFunctionWithName:",Id=>send!(ld,c"name";Id);Id));
            let mask = (self.constants.mask)(send!(function.0,c"functionConstantsDictionary";Id));
            mask != 0 && mask & ((1 << 31) | (1 << 3)) == 0
        }
    }
    unsafe fn find(&'static self, d: Id, archived: *mut i32) -> Id {
        unsafe {
            let (mut run, mut bundle, mut used) = (0, 0, NIL);
            let mut ps = (self.lookup)(d, 1, &mut run, &mut bundle, &mut used);
            if !ps.is_null() {
                let counter = if bundle != 0 { self.archived } else { self.run };
                counter.fetch_add(1, SeqCst);
                if run != 0 && *self.compact != 0 && self.warm.load(SeqCst) != 0 {
                    self.enqueue(if used.is_null() { d } else { used }, true);
                } else if !archived.is_null() {
                    *archived = 1
                }
            } else if count(*self.bundles) > 0 {
                ps = (self.unindexed)(d);
                if ps.is_null() {
                    let fb = (self.fallback)(d);
                    if !fb.is_null() {
                        ps = (self.unindexed)(fb)
                    }
                }
                if !ps.is_null() {
                    self.archived.fetch_add(1, SeqCst);
                    if !archived.is_null() {
                        *archived = 1
                    }
                }
            }
            ps
        }
    }
    unsafe fn build(
        &'static self,
        f: Id,
        off: u64,
        sb: u32,
        error: *mut Id,
        archived: *mut i32,
    ) -> Id {
        unsafe {
            if !archived.is_null() {
                *archived = 0
            }
            (self.init)();
            let fd = (self.descriptor)(f, off, sb);
            let t0 = (self.clock)();
            let mut d = Owned(NIL);
            if is(fd, c"MTL4LibraryFunctionDescriptor") || self.host_constants(fd) {
                d = Owned(send!(class(c"MTL4ComputePipelineDescriptor"),c"new";Id));
                send!(d.0,c"setComputeFunctionDescriptor:",Id=>fd;());
                let ps = self.find(d.0, archived);
                self.lookup_ns
                    .fetch_add((self.clock)().wrapping_sub(t0), SeqCst);
                if !ps.is_null() {
                    return ps;
                }
            }
            let start = (self.clock)();
            let offline = *self.tool != 0 && !(*self.compiler).is_null() && !d.0.is_null();
            let mut capture = d.0;
            let ps = if offline {
                // The tool needs only a captured binary. Bypass a redundant
                // device compile and the single-threaded harvest queue.
                (self.capture)(d.0, error, null_mut())
            } else {
                let sparse = off & SPARSE != 0 && (self.sparse)(fd) != 0;
                let fallback = if d.0.is_null() {
                    NIL
                } else {
                    (self.fallback)(d.0)
                };
                let compile = |flags, e| (self.compile)((self.specialize)(f, flags, sb), e);
                if sparse && (self.known_bad)(fd, NIL, NIL) != 0 {
                    if !fallback.is_null() {
                        capture = fallback
                    }
                    compile(off & !SPARSE, error)
                } else {
                    let mut first = NIL;
                    let ps = compile(off, &mut first);
                    if ps.is_null() && sparse && (self.died)(first) != 0 {
                        let mut second = NIL;
                        let retry = compile(off & !SPARSE, &mut second);
                        if retry.is_null() {
                            if !error.is_null() {
                                *error = if second.is_null() { first } else { second }
                            }
                            return NIL;
                        }
                        (self.mark_bad)(fd, NIL, NIL);
                        note!(
                            "compute pipeline compiled with dm_sparse_off=false after compiler crash"
                        );
                        if !fallback.is_null() {
                            capture = fallback
                        }
                        retry
                    } else {
                        if !error.is_null() && !first.is_null() {
                            *error = first
                        }
                        ps
                    }
                }
            };
            if !ps.is_null() {
                self.built.fetch_add(1, SeqCst);
                self.build_ns
                    .fetch_add((self.clock)().wrapping_sub(start), SeqCst);
                if !offline {
                    self.enqueue(capture, false)
                }
            }
            ps
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_harvest(h: &'static Host, descriptor: Id, compact: i32) {
    unsafe { h.enqueue(descriptor, compact != 0) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_host_fc(h: &Host, fd: Id) -> i32 {
    unsafe { i32::from(h.host_constants(fd)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_compute(
    h: &'static Host,
    f: Id,
    off: i32,
    sb: u32,
    error: *mut Id,
    archived: *mut i32,
) -> Id {
    unsafe { h.build(f, off as u64, sb, error, archived) }
}

struct Visible<'a> {
    h: &'a Host,
    lib: Id,
    names: Id,
    bins: Id,
    indices: &'a [usize],
    wide: bool,
    // Accessed only under the cache's monitor until dispatch_apply_f returns.
    failure: UnsafeCell<Option<(Owned, Owned)>>,
}
unsafe extern "C" fn compile_visible(ctx: Id, i: usize) {
    pooled(|| unsafe {
        let job = &*ctx.cast::<Visible<'_>>();
        let vi = job.indices[i];
        let mut name = at(job.names, vi);
        let mut error = NIL;
        let mut binary = Owned(NIL);
        if is(name, c"NSString") {
            let raw = Owned(send!(job.lib,c"newFunctionWithName:",Id=>name;Id));
            if !raw.0.is_null() {
                let fd = send!(class(c"MTLFunctionDescriptor"),c"functionDescriptor";Id);
                send!(fd,c"setName:",Id=>name;());
                send!(fd,c"setOptions:",usize=>1;());
                let fc = send!(raw.0,c"functionConstantsDictionary";Id);
                if count(fc) != 0 {
                    let cv = job.h.constants.make(fc, false, false, job.wide);
                    send!(fd,c"setConstantValues:",Id=>cv.0;());
                }
                binary = Owned(
                    send!(job.lib,c"newFunctionWithDescriptor:error:",Id=>fd,*mut Id=>&mut error;Id),
                );
            }
        } else {
            name = string(c"<non-string>")
        }
        objc_sync_enter(job.bins);
        if !binary.0.is_null() {
            send!(job.bins,c"setObject:atIndexedSubscript:",Id=>binary.0,usize=>vi;());
        } else if (*job.failure.get()).is_none() {
            *job.failure.get() = Some((Owned(objc_retain(name)), Owned(objc_retain(error))));
        }
        objc_sync_exit(job.bins);
    })
}

unsafe fn rt_error(slot: *mut Id, code: isize, why: &str) {
    if !slot.is_null() {
        unsafe {
            let info = send!(class(c"NSDictionary"),c"dictionaryWithObject:forKey:",Id=>ns(why),Id=>NSLocalizedDescriptionKey;Id);
            *slot = send!(class(c"NSError"),c"errorWithDomain:code:userInfo:",Id=>string(c"dmsh.rt"),isize=>code,Id=>info;Id);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_visible(
    h: &Host,
    lib: Id,
    entry: Id,
    name: Id,
    names: Id,
    want: Id,
    bins: Id,
    base_io: *mut Id,
    out: *mut Id,
    error: *mut Id,
) -> Id {
    unsafe {
        if lib.is_null() {
            rt_error(error, 1, "visible_functions without backing MTLLibrary");
            return NIL;
        }
        let n = count(names);
        let empty = send!(class(c"NSNull"),c"null";Id);
        for _ in count(bins)..n {
            add(bins, empty)
        }
        let mut indices = Vec::new();
        if !want.is_null() {
            let mut vi = send!(want,c"firstIndex";usize);
            while vi < n {
                if at(bins, vi) == empty {
                    indices.push(vi)
                }
                vi = send!(want,c"indexGreaterThanIndex:",usize=>vi;usize);
            }
        }
        let mut base = if base_io.is_null() { NIL } else { *base_io };
        if indices.is_empty() && !out.is_null() && !(*out).is_null() && !base.is_null() {
            return NIL;
        }
        let job = Visible {
            h,
            lib,
            names,
            bins,
            indices: &indices,
            wide: h.wide.load(Relaxed) != 0,
            failure: UnsafeCell::new(None),
        };
        let start = (h.clock)();
        if !indices.is_empty() {
            dispatch_apply_f(
                indices.len(),
                dispatch_get_global_queue(USER_INITIATED, 0),
                (&raw const job).cast_mut().cast(),
                compile_visible,
            );
        }
        if let Some((bad, e)) = job.failure.into_inner() {
            if !error.is_null() {
                if !e.0.is_null() {
                    *error = objc_autorelease(objc_retain(e.0));
                } else {
                    let p = utf8(bad.0);
                    let label = if p.is_null() {
                        String::new()
                    } else {
                        CStr::from_ptr(p).to_string_lossy().into_owned()
                    };
                    rt_error(error, 2, &format!("visible function {label} not found"));
                }
            }
            return NIL;
        }
        if base.is_null() {
            let d = Owned(send!(class(c"MTLComputePipelineDescriptor"),c"new";Id));
            send!(d.0,c"setComputeFunction:",Id=>(h.fn_dev)(entry);());
            send!(d.0,c"setSupportAddingBinaryFunctions:",bool=>true;());
            base = objc_autorelease(
                send!(*h.device,c"newComputePipelineStateWithDescriptor:options:reflection:error:",Id=>d.0,usize=>0,*mut Id=>null_mut(),*mut Id=>error;Id),
            );
            if base.is_null() {
                return NIL;
            }
            if !base_io.is_null() {
                objc_storeStrong(base_io, base)
            }
        }
        let active = send!(class(c"NSMutableArray"),c"array";Id);
        for vi in 0..n {
            let bin = at(bins, vi);
            if bin != empty {
                add(active, bin)
            }
        }
        let ps = if count(active) != 0 {
            objc_autorelease(
                send!(base,c"newComputePipelineStateWithAdditionalBinaryFunctions:error:",Id=>active,*mut Id=>error;Id),
            )
        } else {
            base
        };
        if ps.is_null() {
            return NIL;
        }
        let desc =
            send!(class(c"MTLVisibleFunctionTableDescriptor"),c"visibleFunctionTableDescriptor";Id);
        send!(desc,c"setFunctionCount:",usize=>n;());
        let table = Owned(send!(ps,c"newVisibleFunctionTableWithDescriptor:",Id=>desc;Id));
        if table.0.is_null() {
            rt_error(error, 3, "could not create visible function table");
            return NIL;
        }
        for vi in 0..n {
            let bin = at(bins, vi);
            if bin != empty {
                let handle = send!(ps,c"functionHandleWithFunction:",Id=>bin;Id);
                send!(table.0,c"setFunction:atIndex:",Id=>handle,usize=>vi;());
            }
        }
        (h.residency)(table.0);
        if !out.is_null() {
            objc_storeStrong(out, table.0)
        }
        note!(
            "ray tracing: compiled %lu/%lu visible entry functions for %s in %.2fs",
            indices.len(),
            n,
            utf8(name),
            ((h.clock)() - start) as f64 / 1e9
        );
        ps
    }
}
