// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Offline and live shader-pair prebuild. The same prepare counters and
//! function-claim mutex are used by the draw, prewarm and teardown paths.
use super::*;
use std::collections::{HashMap, HashSet};

unsafe extern "C" {
    fn CC_SHA256(bytes: *const c_void, count: u32, out: *mut u8) -> *mut u8;
    fn realloc(p: Id, size: usize) -> Id;
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn pthread_cond_broadcast(cv: Id) -> i32;
    fn pthread_cond_timedwait_relative_np(cv: Id, mu: Id, delay: *const [i64; 2]) -> i32;
    fn sysctlbyname(name: Text, buffer: Id, len: *mut usize, new: Id, new_len: usize) -> i32;
    fn getenv(name: Text) -> *mut c_char;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Later {
    pair: i32,
    n: i32,
    keys: [u64; 3],
}
#[repr(C)]
struct Host {
    running: Counter,
    flushing: Counter,
    next: Counter,
    done: Counter,
    built: Counter,
    archived: Counter,
    skipped: Counter,
    failed: Counter,
    deferred: Counter,
    known_count: Counter,
    absent: Counter,
    stop: Counter,
    teardown: Counter,
    depth: Counter,
    sweep_pairs: Counter,
    capture: Counter,
    cap_off: Counter,
    discarded: Total,
    known: *mut Id,
    fails: *mut Id,
    missing: *mut Id,
    fail_lock: *mut u32,
    later: *mut *mut Later,
    pending: *mut i32,
    capacity: *mut i32,
    mutex: Id,
    cv: Id,
    busy_count: *const i32,
    compiler: *const Id,
    bundles: *const Id,
    bundle_dir: *const Id,
    whole: *const i32,
    archive_dir: *const Id,
    map_path: *const Id,
    clock: Clock,
    bg: unsafe extern "C" fn() -> Id,
    map: Void,
    init: Void,
    sweep: Void,
    flush: Void,
    flush_wait: Void,
    package: Enabled,
    recover: Enabled,
    prepare: Enabled,
    hybrid: Enabled,
    chain: unsafe extern "C" fn() -> Text,
    os: unsafe extern "C" fn() -> Id,
    busy: unsafe extern "C" fn(*const u64, i32) -> i32,
    ids: unsafe extern "C" fn(Id, *mut u64) -> i32,
    library_index: unsafe extern "C" fn(Id) -> u8,
    library_dir: unsafe extern "C" fn(u8) -> Id,
    exists: unsafe extern "C" fn(Id) -> i32,
    data: unsafe extern "C" fn(Id) -> Id,
    library: unsafe extern "C" fn(Id, *mut Id) -> Id,
    specialize: unsafe extern "C" fn(Id, Id) -> Id,
    fits: Enabled,
    constants: Constants,
    indexed: unsafe extern "C" fn(Id, i32, *mut i32, *mut u64, *mut Id) -> i32,
    build: unsafe extern "C" fn(Id, *mut Id, i32, *mut i32, i32, *mut i32, *mut Id) -> Id,
    render: unsafe extern "C" fn(Id) -> Id,
    fallback: unsafe extern "C" fn(Id) -> Id,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct Pair {
    row: String,
    split: usize,
}
impl Pair {
    fn vertex(&self) -> &str {
        &self.row[..self.split]
    }
    fn fragment(&self) -> &str {
        &self.row[self.split + 1..]
    }
}

// File boundaries reset cover mode. Only the first two columns participate
// in deduplication, even when a row carries extra offline metadata.
fn pairs(files: &[&str]) -> Vec<Pair> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for text in files {
        let mut cover = false;
        for line in text.split('\n') {
            if line.starts_with('#') {
                if line
                    .strip_prefix("# cover")
                    .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with([':', ' ', '\t']))
                {
                    cover = true;
                } else if line.starts_with("# kind:") {
                    cover = false;
                }
            } else if !cover && let Some((v, fields)) = line.split_once('\t') {
                let n = v.len() + 1 + fields.find('\t').unwrap_or(fields.len());
                if seen.insert(&line[..n]) {
                    out.push(Pair {
                        row: line[..n].to_owned(),
                        split: v.len(),
                    });
                }
            }
        }
    }
    out
}

// Group the longest runs first. Sorting indices instead of repeatedly
// indexing Foundation arrays keeps the comparator off the ObjC runtime
// for the normal ASCII shader keys. Stable ties preserve the file order.
fn order(rows: &[Pair]) -> Vec<usize> {
    let mut counts = HashMap::new();
    for row in rows {
        *counts.entry(row.vertex()).or_insert(0usize) += 1;
    }
    let freq: Vec<_> = rows.iter().map(|row| counts[row.vertex()]).collect();
    let mut ord: Vec<_> = (0..rows.len()).collect();
    ord.sort_by(|&a, &b| {
        freq[b].cmp(&freq[a]).then_with(|| {
            let v = rows[a].vertex();
            let w = rows[b].vertex();
            if v.is_ascii() && w.is_ascii() {
                v.cmp(w)
            } else {
                unsafe { send!(ns(v),c"compare:",Id=>ns(w);isize).cmp(&0) }
            }
        })
    });
    ord
}

fn stamp(chain: &str, text: &str, zero: bool) -> String {
    let mut hash = [0u8; 32];
    // Match the host's CC_LONG length and eight-byte cache fingerprint.
    unsafe { CC_SHA256(text.as_ptr().cast(), text.len() as u32, hash.as_mut_ptr()) };
    let tag = u64::from_be_bytes(hash[..8].try_into().unwrap());
    let near = if zero { "0" } else { "-w" };
    format!(
        "chain\t{chain}\ndepth\tnear={near}\npairs\t{}\t{tag:016x}\n",
        text.len()
    )
}
fn complete(have: &str, want: &str, absent: impl FnOnce(&str) -> bool) -> bool {
    let Some(libs) = have.strip_prefix(want) else {
        return false;
    };
    if libs == "libs\tall\n" {
        return true;
    }
    libs.strip_prefix("libs\tmissing\t")
        .and_then(|s| s.strip_suffix('\n'))
        .is_some_and(|name| !name.is_empty() && !name.contains(['/', '\t', '\n']) && absent(name))
}
fn failures<'a>(text: &'a str, want: &str) -> Option<HashMap<String, &'a str>> {
    let mut failed = HashMap::new();
    let mut head = String::new();
    for line in text
        .split('\n')
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let mut c = line.split('\t');
        if let (Some("fail"), Some(v), Some(f)) = (c.next(), c.next(), c.next()) {
            failed.insert(format!("{v}\t{f}"), line);
        } else {
            head.push_str(line);
            head.push('\n');
        }
    }
    (head == want).then_some(failed)
}

unsafe fn text(value: Id) -> String {
    unsafe {
        let p = utf8(value);
        if p.is_null() {
            return String::new();
        }
        let n = send!(value,c"lengthOfBytesUsingEncoding:",usize=>4;usize);
        String::from_utf8_lossy(std::slice::from_raw_parts(p.cast(), n)).into_owned()
    }
}
unsafe fn read(path: Id) -> Option<String> {
    unsafe {
        if path.is_null() {
            return None;
        }
        let s = send!(class(c"NSString"),c"stringWithContentsOfFile:encoding:error:",Id=>path,usize=>4,*mut Id=>null_mut();Id);
        (!s.is_null()).then(|| text(s))
    }
}
unsafe fn write(path: Id, value: &str) {
    unsafe {
        send!(ns(value),c"writeToFile:atomically:encoding:error:",Id=>path,bool=>true,usize=>4,*mut Id=>null_mut();bool);
    }
}
unsafe fn setting(name: &CStr) -> Option<&CStr> {
    unsafe {
        let s = getenv(name.as_ptr());
        (!s.is_null()).then(|| CStr::from_ptr(s))
    }
}
impl Host {
    unsafe fn lib_dir(&self, key: Id) -> Id {
        unsafe { (self.library_dir)((self.library_index)(key)) }
    }
    unsafe fn done_stamp(&self, have: &str, want: &str) -> bool {
        complete(have, want, |name| unsafe {
            let name = ns(name);
            (self.exists)(child(self.lib_dir(name), name)) == 0
        })
    }
    unsafe fn lib_path(&self, k: Id, suffix: &CStr) -> Id {
        unsafe {
            let name = send!(k,c"stringByAppendingString:",Id=>string(suffix);Id);
            let path = child(self.lib_dir(k), name);
            if (self.exists)(path) != 0 {
                return path;
            }
            self.absent.fetch_add(1, SeqCst);
            os_unfair_lock_lock(self.fail_lock);
            if (*self.missing).is_null() {
                objc_storeStrong(self.missing, name)
            }
            os_unfair_lock_unlock(self.fail_lock);
            NIL
        }
    }
    unsafe fn json(&self, k: Id) -> Id {
        unsafe {
            let name = send!(k,c"stringByAppendingString:",Id=>string(c"_b.json");Id);
            let data = (self.data)(child(self.lib_dir(k), name));
            if data.is_null() {
                return NIL;
            }
            send!(class(c"NSJSONSerialization"),c"JSONObjectWithData:options:error:",Id=>data,usize=>0,*mut Id=>null_mut();Id)
        }
    }
    unsafe fn function(&self, lib: Id, name: Id) -> Id {
        unsafe {
            let f = Owned(send!(lib,c"newFunctionWithName:",Id=>name;Id));
            if f.0.is_null() {
                return NIL;
            }
            let ld = objc_autorelease(send!(class(c"MTL4LibraryFunctionDescriptor"),c"new";Id));
            send!(ld,c"setLibrary:",Id=>lib;());
            send!(ld,c"setName:",Id=>name;());
            let fc = send!(f.0,c"functionConstantsDictionary";Id);
            if count(fc) == 0 {
                return ld;
            }
            let constants = self.constants.make(fc, true, (self.fits)() != 0, false);
            (self.specialize)(ld, constants.0)
        }
    }
    unsafe fn descriptor(&self, v: Id, f: Id, zero: bool) -> Id {
        unsafe {
            let vj = self.json(v);
            let fj = self.json(f);
            if vj.is_null() && self.lib_path(v, c"_b.json").is_null()
                || fj.is_null() && self.lib_path(f, c"_b.json").is_null()
            {
                return NIL;
            }
            let chain = string(CStr::from_ptr((self.chain)()));
            if !send!(key(vj,c"chain"),c"isEqual:",Id=>chain;bool)
                || !send!(key(fj,c"chain"),c"isEqual:",Id=>chain;bool)
                || !key(vj, c"mesh_stage").is_null()
            {
                return NIL;
            }
            let pull = key(vj, c"pull");
            let pulling = is(pull, c"NSDictionary");
            let raster = key(fj, c"raster");
            if !pulling && count(key(vj, c"vertex_inputs")) != 0
                || send!(key(vj,c"layer_out"),c"boolValue";bool)
                || is(raster, c"NSDictionary")
                    && send!(key(raster,c"primitive_id"),c"intValue";i32) != 0
            {
                return NIL;
            }
            let entry = if zero && !key(vj, c"entry_z").is_null() {
                c"entry_z"
            } else {
                c"entry"
            };
            let mut ve = key(vj, entry);
            if pulling {
                let p = key(pull, entry);
                if is(p, c"NSString") && send!(p,c"length";usize) != 0 {
                    ve = p
                }
            }
            let mut fe = key(fj, c"entry");
            if fe.is_null() {
                fe = string(c"main0")
            }
            let vp = self.lib_path(
                v,
                if pulling {
                    c"_bp.metallib"
                } else {
                    c"_b.metallib"
                },
            );
            if vp.is_null() {
                return NIL;
            }
            let fp = self.lib_path(f, c"_b.metallib");
            if fp.is_null() {
                return NIL;
            }
            let mut error = NIL;
            let vl = (self.library)(vp, &mut error);
            if vl.is_null() {
                return NIL;
            }
            let fl = (self.library)(fp, &mut error);
            let vf = self.function(vl, ve);
            let ff = self.function(fl, fe);
            if vf.is_null() || ff.is_null() {
                return NIL;
            }
            let d = objc_autorelease(send!(class(c"MTL4RenderPipelineDescriptor"),c"new";Id));
            send!(d,c"setVertexFunctionDescriptor:",Id=>vf;());
            send!(d,c"setFragmentFunctionDescriptor:",Id=>ff;());
            let layout = send!(class(c"MTLVertexDescriptor"),c"vertexDescriptor";Id);
            send!(d,c"setVertexDescriptor:",Id=>layout;());
            send!(d,c"setRasterSampleCount:",usize=>1;());
            let colors = send!(d,c"colorAttachments";Id);
            for i in 0..8 {
                let a = at(colors, i);
                send!(a,c"setPixelFormat:",usize=>263;());
                send!(a,c"setWriteMask:",usize=>16;());
                send!(a,c"setBlendingState:",isize=>2;());
                send!(a,c"setSourceRGBBlendFactor:",usize=>19;());
                send!(a,c"setDestinationRGBBlendFactor:",usize=>19;());
                send!(a,c"setSourceAlphaBlendFactor:",usize=>19;());
                send!(a,c"setDestinationAlphaBlendFactor:",usize=>19;());
                send!(a,c"setRgbBlendOperation:",usize=>5;());
                send!(a,c"setAlphaBlendOperation:",usize=>5;());
            }
            d
        }
    }
}

impl Host {
    // The claim list and this queue share the mutex and condition. A release
    // can therefore never be missed between the busy check and the wait.
    unsafe fn defer(&self, row: Later) {
        unsafe {
            pthread_mutex_lock(self.mutex);
            let n = *self.pending;
            if n == *self.capacity {
                let cap = if n == 0 {
                    256
                } else {
                    n.checked_mul(2).unwrap_or_else(|| std::process::abort())
                };
                let buf = realloc((*self.later).cast(), cap as usize * size_of::<Later>());
                if buf.is_null() {
                    std::process::abort()
                }
                *self.capacity = cap;
                *self.later = buf.cast();
            }
            (*self.later).add(n as usize).write(row);
            *self.pending = n + 1;
            self.deferred.fetch_add(1, SeqCst);
            pthread_cond_broadcast(self.cv);
            pthread_mutex_unlock(self.mutex);
        }
    }
    unsafe fn take(&self, wait: bool) -> Option<usize> {
        unsafe {
            pthread_mutex_lock(self.mutex);
            let found = 'search: loop {
                let n = *self.pending as usize;
                for i in 0..n {
                    let row = (*self.later).add(i);
                    if (self.busy)((*row).keys.as_ptr(), (*row).n) == 0
                        && *self.busy_count + (*row).n <= 256
                    {
                        let index = (*row).pair as usize;
                        *row = *(*self.later).add(n - 1);
                        *self.pending -= 1;
                        break 'search Some(index);
                    }
                }
                if !wait || n == 0 || self.stop.load(SeqCst) != 0 || self.teardown.load(SeqCst) != 0
                {
                    break None;
                }
                // Teardown does not signal the compiler condition.
                pthread_cond_timedwait_relative_np(self.cv, self.mutex, &[1, 0]);
            };
            pthread_mutex_unlock(self.mutex);
            found
        }
    }
    unsafe fn prepare_pair(&self, p: &Pair, index: usize, zero: bool) -> Option<Later> {
        unsafe {
            if count(*self.known) > 0
                && !send!(*self.known,c"objectForKey:",Id=>ns(&p.row);Id).is_null()
            {
                self.skipped.fetch_add(1, SeqCst);
                self.known_count.fetch_add(1, SeqCst);
                return None;
            }
            let v = ns(p.vertex());
            let f = ns(p.fragment());
            let d = self.descriptor(v, f, zero);
            if d.is_null() {
                self.skipped.fetch_add(1, SeqCst);
                return None;
            }
            if (self.indexed)(d, 0, null_mut(), null_mut(), null_mut()) != 0 {
                self.archived.fetch_add(1, SeqCst);
                return None;
            }
            let mut err = NIL;
            let mut busy = 0;
            let ps = (self.build)(d, &mut err, 0, null_mut(), 0, &mut busy, null_mut());
            if busy != 0 {
                let mut row = Later {
                    pair: index as i32,
                    ..Later::default()
                };
                row.n = (self.ids)(d, row.keys.as_mut_ptr());
                return Some(row);
            }
            if !ps.is_null() {
                self.built.fetch_add(1, SeqCst);
            } else {
                if self.failed.fetch_add(1, SeqCst) < 4 {
                    note!(
                        "[RED] pipeline prebuild: the base of %s + %s failed: %s",
                        utf8(v),
                        utf8(f),
                        error_text(err)
                    );
                }
                let description = send!(err,c"localizedDescription";Id);
                let reason = if description.is_null() {
                    String::from("no error")
                } else {
                    text(description)
                };
                let why = reason.split_whitespace().collect::<Vec<_>>().join(" ");
                let row = ns(&format!("fail\t{}\t{why}", p.row));
                os_unfair_lock_lock(self.fail_lock);
                add(*self.fails, row);
                os_unfair_lock_unlock(self.fail_lock);
            }
            None
        }
    }
    unsafe fn archive_matches(&self, want: &str, zero: bool) -> bool {
        unsafe {
            let have = read(child(*self.bundle_dir, string(c"prebuilt.tsv")));
            if have.as_deref() == Some(want) {
                return true;
            }
            let opposite = if zero {
                "depth\tnear=-w"
            } else {
                "depth\tnear=0"
            };
            let mismatch = have.as_ref().is_some_and(|s| s.contains(opposite));
            let show = |s: &str| {
                ns(&s
                    .trim_matches([
                        '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
                    ])
                    .replace('\n', "; ")
                    .replace('\t', " "))
            };
            note!(
                "pipeline archive bundled with the app: made for %s, this run needs %s: the device builds the bases it does not hold%s",
                utf8(show(have.as_deref().unwrap_or("(no prebuilt.tsv)"))),
                utf8(show(want)),
                if mismatch {
                    c" (the game's depth mode is not the one built for: the profile key depth_mode)"
                } else {
                    c""
                }
                .as_ptr()
            );
            false
        }
    }
    unsafe fn covers(&self, rows: &[Pair], want: &str, zero: bool, rest: &str) -> bool {
        unsafe {
            if !self.archive_matches(want, zero) {
                return false;
            }
            if *self.whole == 0 {
                note!(
                    "pipeline archive bundled with the app: one of its files is missing or did not open (above): the device builds the bases it does not hold"
                );
                return false;
            }
            let left: HashSet<_> = pairs(&[rest]).into_iter().map(|p| p.row).collect();
            let cand: Vec<_> = rows.iter().filter(|r| !left.contains(&r.row)).collect();
            let start = (self.clock)();
            let mut probes = 0;
            let mut hits = 0;
            let n = cand.len().min(16);
            for k in 0..n {
                let p = cand[k * cand.len() / n];
                pooled(|| {
                    let d = self.descriptor(ns(p.vertex()), ns(p.fragment()), zero);
                    if d.is_null() {
                        return;
                    }
                    probes += 1;
                    let mut ps = (self.render)(d);
                    if ps.is_null() {
                        let fb = (self.fallback)(d);
                        if !fb.is_null() {
                            ps = (self.render)(fb)
                        }
                    }
                    hits += i32::from(!ps.is_null());
                });
            }
            let ok = probes > 0 && hits == probes;
            note!(
                "pipeline archive bundled with the app: %s (%d of %d probed bases found, %.1f ms)%s",
                if ok {
                    c"holds the bases of every shader pair"
                } else {
                    c"this system does not take its bases"
                }
                .as_ptr(),
                hits,
                probes,
                ((self.clock)() - start) as f64 / 1e6,
                if ok { c"" } else { c": the device builds them" }.as_ptr()
            );
            ok
        }
    }
    unsafe fn load_failures(&self, path: Id, head: &str) -> bool {
        unsafe {
            let known = send!(class(c"NSMutableDictionary"),c"dictionary";Id);
            objc_storeStrong(self.known, known);
            objc_storeStrong(self.fails, send!(class(c"NSMutableArray"),c"array";Id));
            self.known_count.store(0, SeqCst);
            let Some(txt) = read(path) else { return false };
            let Some(failures) = failures(&txt, head) else {
                return true;
            };
            for (name, row) in failures {
                send!(known,c"setObject:forKey:",Id=>ns(row),Id=>ns(&name);());
            }
            false
        }
    }
    unsafe fn finish_sweep(&self, kind: i32) {
        self.sweep_pairs.store(kind, SeqCst);
        unsafe { (self.sweep)() }
    }
}

struct Job {
    h: &'static Host,
    rows: Vec<Pair>,
    order: Vec<usize>,
    zero: bool,
    stamp: Owned,
    fail: Owned,
    want: String,
    head: String,
    start: u64,
    done: i32,
    discarded: u64,
}
impl Job {
    unsafe fn one(&self, index: usize) {
        let h = self.h;
        unsafe {
            if let Some(row) = pooled(|| h.prepare_pair(&self.rows[index], index, self.zero)) {
                h.defer(row);
                return;
            }
            let d = h.done.fetch_add(1, SeqCst) + 1;
            if d % 1000 == 0 {
                note!(
                    "pipeline prebuild: %d of %d pairs, %d built, %d already archived, %d left to the draws, %d failed, %.0f s",
                    d,
                    self.rows.len() as i32,
                    h.built.load(SeqCst),
                    h.archived.load(SeqCst),
                    h.skipped.load(SeqCst),
                    h.failed.load(SeqCst),
                    ((h.clock)() - self.start) as f64 / 1e9
                );
            }
        }
    }
    unsafe fn finish(&self) {
        let h = self.h;
        let n = self.rows.len() as i32;
        unsafe {
            h.flushing.store(1, SeqCst);
            (h.flush_wait)();
            let missing = if (h.package)() != 0 { (h.recover)() } else { 0 };
            let intact = if (h.package)() != 0 {
                missing == 0
            } else {
                h.discarded.load(SeqCst) == self.discarded
            } && h.cap_off.load(SeqCst) == 0;
            let existing = send!(*h.known,c"allValues";Id);
            let fails = send!(existing,c"arrayByAddingObjectsFromArray:",Id=>*h.fails;Id);
            if count(fails) > 0 {
                let lines = text(send!(fails,c"componentsJoinedByString:",Id=>string(c"\n");Id));
                write(
                    self.fail.0,
                    &format!(
                        "# pipeline prebuild: pairs whose base failed to build on this system build, left to the draws until it or the stamp changes (nvn_mtl.m, pre_fail_load)\n{}{lines}\n",
                        self.head
                    ),
                );
            } else {
                unlink(file_name(self.fail.0));
            }
            // Only a full pass with no discarded period can claim the stamp.
            if h.next.load(SeqCst) >= n && *h.pending == 0 && intact {
                let suffix = if (*h.missing).is_null() {
                    String::from("libs\tall\n")
                } else {
                    format!("libs\tmissing\t{}\n", text(*h.missing))
                };
                write(self.stamp.0, &format!("{}{suffix}", self.want));
            }
            note!(
                "pipeline prebuild done: %d pairs, %d bases built, %d already archived, %d left to the draws, %d failed, %.1f s; %d times a pair was put back while another capture had one of its shader functions (fn_claim)",
                n,
                h.built.load(SeqCst),
                h.archived.load(SeqCst),
                h.skipped.load(SeqCst),
                h.failed.load(SeqCst),
                ((h.clock)() - self.start) as f64 / 1e9,
                h.deferred.load(SeqCst)
            );
            if h.done.load(SeqCst) - self.done == n && h.stop.load(SeqCst) == 0 {
                h.finish_sweep(1)
            }
            if h.absent.load(SeqCst) != 0 {
                note!(
                    "[RED] pipeline prebuild: %d pairs need a library file this app does not carry (first: %s), left to the draws until a package with them is installed (the pulling libraries <key>_bp.metallib: an IPA packed with IOS_PULL=0 leaves them out)",
                    h.absent.load(SeqCst),
                    utf8(*h.missing)
                );
            }
            if count(fails) > 0 {
                note!(
                    "pipeline prebuild: %lu pairs whose base failed are left to the draws (%s; %d of them failed on an earlier start of this system build, not built again); another system build tries them again",
                    count(fails),
                    utf8(self.fail.0),
                    h.known_count.load(SeqCst)
                );
            }
        }
    }
}

// All workers borrow one immutable Job. Only the group's completion handler
// reclaims it, including the wait-on-caller tool path.
unsafe extern "C" fn worker(ctx: Id) {
    unsafe {
        let job = &*ctx.cast::<Job>();
        let h = job.h;
        let n = job.rows.len() as i32;
        while h.stop.load(SeqCst) == 0 && h.teardown.load(SeqCst) == 0 {
            if let Some(i) = h.take(false) {
                job.one(i);
                continue;
            }
            let i = h.next.fetch_add(1, SeqCst);
            if i >= n {
                if i == n {
                    (h.flush)()
                }
                break;
            }
            job.one(job.order[i as usize]);
        }
        while h.teardown.load(SeqCst) == 0 {
            let Some(i) = h.take(true) else { break };
            job.one(i)
        }
    }
}
unsafe extern "C" fn finished(ctx: Id) {
    unsafe {
        let job = Box::from_raw(ctx.cast::<Job>());
        let h = job.h;
        if h.teardown.load(SeqCst) == 0 {
            pooled(|| job.finish())
        }
        drop(job);
        h.running.store(0, SeqCst);
        h.flushing.store(0, SeqCst);
        dispatch_group_leave((h.bg)());
    }
}

struct Inputs {
    pp: Id,
    pp2: Id,
    first: Option<String>,
    second: Option<String>,
    zero: bool,
    chain: String,
}
impl Inputs {
    unsafe fn load(h: &Host) -> Self {
        unsafe {
            let dir = send!(*h.map_path,c"stringByDeletingLastPathComponent";Id);
            let pp = child(dir, string(c"shader_pairs.tsv"));
            let pp2 = if let Some(path) = setting(c"DM_PSO_PAIRS").filter(|p| !p.is_empty()) {
                string(path)
            } else {
                child(dir, string(c"pso_pairs.tsv"))
            };
            Self {
                pp,
                pp2,
                first: read(pp),
                second: read(pp2),
                zero: h.depth.load(SeqCst) != 0,
                chain: CStr::from_ptr((h.chain)()).to_string_lossy().into_owned(),
            }
        }
    }
    fn fingerprint(&self) -> String {
        let mut txt = self.first.clone().unwrap_or_default();
        txt.push_str(self.second.as_deref().unwrap_or_default());
        stamp(&self.chain, &txt, self.zero)
    }
}
impl Host {
    unsafe fn current(&self) -> bool {
        unsafe {
            let Some(have) =
                read(child(*self.archive_dir, string(c"prebuilt.tsv"))).filter(|t| !t.is_empty())
            else {
                return false;
            };
            (self.map)();
            if send!(*self.map_path,c"length";usize) == 0 {
                return false;
            }
            let input = Inputs::load(self);
            if input.first.is_none() {
                return false;
            }
            if self.done_stamp(&have, &input.fingerprint()) {
                return true;
            }
            count(*self.bundles) != 0
                && send!(*self.bundle_dir,c"length";usize) != 0
                && read(child(*self.bundle_dir, string(c"rest_pairs.tsv")))
                    .filter(|r| !r.is_empty())
                    .is_some_and(|rest| {
                        self.done_stamp(&have, &stamp(&input.chain, &rest, input.zero))
                    })
        }
    }
    unsafe fn skip(&self, sweep: i32) -> i32 {
        self.running.store(0, SeqCst);
        if sweep != 0 {
            unsafe { self.finish_sweep(sweep) }
        }
        -1
    }
    unsafe fn run(&'static self, threads: i32, wait: bool, qos: isize) -> i32 {
        unsafe {
            (self.map)();
            (self.init)();
            let bundled = count(*self.bundles) != 0;
            if (*self.compiler).is_null()
                || (!bundled && self.capture.load(SeqCst) == 0)
                || self.running.swap(1, SeqCst) != 0
            {
                return -1;
            }
            let input = Inputs::load(self);
            let Some(first) = &input.first else {
                note!("pipeline prebuild: no %s, nothing to build", utf8(input.pp));
                return self.skip(1);
            };
            let zero = input.zero;
            let mut want = input.fingerprint();
            let mut rows = pairs(&[first, input.second.as_deref().unwrap_or_default()]);
            if rows.is_empty() {
                if bundled {
                    self.archive_matches(&want, zero);
                }
                note!("pipeline prebuild: no prebuild pairs (only padding covers or header)");
                return self.skip(1);
            }
            let mut pp = input.pp;
            let mut two = input.second.is_some();
            if bundled {
                let rp = child(*self.bundle_dir, string(c"rest_pairs.tsv"));
                let rest = read(rp).unwrap_or_default();
                if self.covers(&rows, &want, zero, &rest) {
                    if rest.is_empty() {
                        return self.skip(3);
                    }
                    want = stamp(&input.chain, &rest, zero);
                    rows = pairs(&[&rest]);
                    pp = rp;
                    two = false;
                }
            }
            if self.capture.load(SeqCst) == 0 {
                return self.skip(0);
            }
            let path = child(*self.archive_dir, string(c"prebuilt.tsv"));
            let fail = child(*self.archive_dir, string(c"prebuild_failed.tsv"));
            let head = text((self.os)()) + &want;
            let other = self.load_failures(fail, &head);
            if read(path).is_some_and(|have| self.done_stamp(&have, &want)) && !other {
                return self.skip(2);
            }
            self.absent.store(0, SeqCst);
            objc_storeStrong(self.missing, NIL);
            let n = rows.len() as i32;
            let start = (self.clock)();
            let done = self.done.load(SeqCst);
            let discarded = self.discarded.load(SeqCst);
            note!(
                "pipeline prebuild: %d shader pairs of %s%s%s, %d workers (%s)",
                n,
                utf8(pp),
                if two { c" and " } else { c"" }.as_ptr(),
                if two { utf8(input.pp2) } else { c"".as_ptr() },
                threads,
                if wait {
                    c"tool"
                } else if (self.prepare)() != 0 {
                    c"prepare step, before the first frame"
                } else {
                    c"background"
                }
                .as_ptr()
            );
            self.next.store(0, SeqCst);
            self.flushing.store(0, SeqCst);
            *self.pending = 0;
            self.deferred.store(0, SeqCst);
            let job = Box::new(Job {
                h: self,
                order: order(&rows),
                rows,
                zero,
                stamp: Owned(objc_retain(path)),
                fail: Owned(objc_retain(fail)),
                want,
                head,
                start,
                done,
                discarded,
            });
            let ctx = Box::into_raw(job).cast();
            dispatch_group_enter((self.bg)());
            let group = dispatch_group_create();
            let queue = dispatch_get_global_queue(qos, 0);
            for _ in 0..threads {
                dispatch_group_async_f(group, queue, ctx, worker)
            }
            if wait {
                dispatch_group_wait(group, u64::MAX);
                finished(ctx)
            } else {
                dispatch_group_notify_f(group, queue, ctx, finished)
            }
            dispatch_release(group);
            n
        }
    }
}

fn cpu_count(name: &CStr, default: i32) -> i32 {
    let mut n = 0i32;
    let mut size = size_of::<i32>();
    if unsafe { sysctlbyname(name.as_ptr(), (&raw mut n).cast(), &mut size, NIL, 0) } != 0 || n < 2
    {
        default
    } else {
        n
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_compile_tasks(device: Id) -> i32 {
    unsafe {
        let sel = sel_registerName(c"maximumConcurrentCompilationTaskCount".as_ptr());
        if send!(device,c"respondsToSelector:",Id=>sel;bool) {
            let n = send!(device,c"maximumConcurrentCompilationTaskCount";usize);
            if n >= 2 {
                return n as i32;
            }
        }
    }
    cpu_count(c"hw.activecpu", 2)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_prebuild(h: &'static Host, threads: i32, wait: i32, qos: u32) -> i32 {
    unsafe { h.run(threads, wait != 0, qos as isize) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_prebuild_bg(h: &'static Host, skip: i32) {
    unsafe {
        if skip == 0 && (h.prepare)() != 0 {
            return;
        }
        if skip != 0 || setting(c"DM_PSO_PREBUILD") == Some(c"0") || (h.hybrid)() == 0 {
            h.finish_sweep(if h.current() { 2 } else { 3 });
            return;
        }
        let pc = cpu_count(c"hw.perflevel0.physicalcpu", 4);
        h.run((pc / 2).max(2), false, 0x11);
    }
}
