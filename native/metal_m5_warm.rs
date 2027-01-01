// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Startup warm-key cache. Deduplicate in manifest order, execute the user's
//! outstanding work first, and publish successful records only after the
//! archive flush. The host owns its atomic progress counters and compiler.
use super::*;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering::SeqCst},
};

type Hash = [u8; 32];
#[repr(C)]
struct Control<'a> {
    render: &'a AtomicU64,
    compute: &'a AtomicU64,
    mesh: &'a AtomicU64,
    fz: &'a AtomicU64,
    stale: &'a AtomicU64,
    hits: &'a AtomicU64,
    done: &'a AtomicI64,
    stop: &'a AtomicI32,
    capped: &'a AtomicI32,
    budget: &'a AtomicI32,
    failed: &'a AtomicI32,
    progress: Id,
    load: unsafe extern "C-unwind" fn() -> Id,
    verify: unsafe extern "C-unwind" fn(Id) -> i32,
    save: unsafe extern "C-unwind" fn(Id),
    hash: unsafe extern "C-unwind" fn(*mut u8, *const u8, Id),
    seen: unsafe extern "C-unwind" fn() -> Id,
    parse: unsafe extern "C-unwind" fn(Id, Id, i64, *mut i64, *mut i64, Id, i32) -> Id,
    cached: unsafe extern "C-unwind" fn(Id, Id, i64, *mut i64, *mut i64) -> Id,
    parse_paths: unsafe extern "C-unwind" fn(Id, i64, *mut i64, *mut i64) -> Id,
    prepare: unsafe extern "C-unwind" fn(Id, i64),
    begin: unsafe extern "C-unwind" fn(Id, i64),
    run: unsafe extern "C-unwind" fn(Id, Id),
    end: unsafe extern "C-unwind" fn(Id, i64),
    batch_begin: unsafe extern "C-unwind" fn(),
    batch_end: unsafe extern "C-unwind" fn(),
    record_begin: unsafe extern "C-unwind" fn(),
    record_end: unsafe extern "C-unwind" fn(
        *mut u32,
        *mut u32,
        *mut Id,
        *mut u32,
        *mut u32,
        *mut u32,
    ) -> Id,
    finish: unsafe extern "C-unwind" fn(),
    prebuild: unsafe extern "C-unwind" fn(),
    workers: unsafe extern "C-unwind" fn() -> i32,
}

#[derive(Default, Clone, Copy)]
#[repr(C)]
struct Stats {
    lines: u32,
    render: u32,
    compute: u32,
    mesh: u32,
    fz: u32,
    stale: u32,
    hits: u32,
}
#[repr(C)]
#[derive(Default)]
struct Record {
    env: Hash,
    file: Hash,
    stats: Stats,
    keys: Id,
    text: Id,
}

unsafe extern "C" {
    fn CC_SHA256(bytes: *const c_void, count: u32, id: *mut u8) -> *mut u8;
    fn pso_manifest_read_data(path: Id) -> Id;
}
unsafe extern "C-unwind" {
    fn feo_m5_read_record(row: Id, record: *mut Record);
    fn feo_m5_save_record(record: *const Record) -> Id;
}
fn hash_bytes(data: Id) -> Hash {
    let mut hash = [0; 32];
    let bytes = send!(data,c"bytes";*const c_void);
    unsafe { CC_SHA256(bytes, length(data) as u32, hash.as_mut_ptr()) };
    hash
}
fn single(obj: Id) -> Id {
    send!(class!(c"NSArray"),c"arrayWithObject:",Id=>obj;Id)
}
fn push_record(list: Id, record: &Record) {
    let object = unsafe { feo_m5_save_record(record) };
    add(list, object);
}
struct Scan {
    file: Hash,
    tasks: Owned,
    lines: i64,
    skipped: i64,
    stale: u32,
}
struct Plan {
    env: Hash,
    cached: i64,
    lines: i64,
    kept: Id,
    new_records: Id,
    scans: Vec<Scan>,
    non_archive: Id,
}

impl Control<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(SeqCst) != 0
    }
    fn snapshot(&self) -> Stats {
        Stats {
            lines: 0,
            render: self.render.load(SeqCst) as u32,
            compute: self.compute.load(SeqCst) as u32,
            mesh: self.mesh.load(SeqCst) as u32,
            fz: self.fz.load(SeqCst) as u32,
            stale: self.stale.load(SeqCst) as u32,
            hits: self.hits.load(SeqCst) as u32,
        }
    }
    fn credit(&self, s: Stats) {
        for (counter, n) in [
            (self.render, s.render),
            (self.compute, s.compute),
            (self.mesh, s.mesh),
            (self.fz, s.fz),
            (self.stale, s.stale),
            (self.hits, s.hits),
        ] {
            counter.fetch_add(u64::from(n), SeqCst);
        }
        self.done.fetch_add(i64::from(s.lines), SeqCst);
    }
    fn uncached(&self, paths: Id, cap: i64, skipped_community: bool) {
        let (mut lines, mut skipped) = (0, 0);
        let tasks = unsafe { (self.parse_paths)(paths, cap, &mut lines, &mut skipped) };
        if skipped_community {
            self.capped.store(1, SeqCst);
        }
        if skipped != 0 || (self.capped.load(SeqCst) != 0 && !skipped_community) {
            unsafe {
                dm_log(c"[dm] [nvn-mtl] pipeline prewarm: capped at %ld rows (%ld more skipped; user list prioritized; DM_PSO_WARM_MAX=0 disables row cap)".as_ptr(),lines,skipped);
            }
        }
        if lines != 0 {
            unsafe { (self.prepare)(tasks, lines) };
        } else {
            empty_list();
        }
    }
}
fn empty_list() {
    unsafe {
        dm_log(
            c"[dm] [nvn-mtl] pipeline prepare: the prewarm lists hold nothing to build".as_ptr(),
        );
    }
}
fn delta(after: Stats, before: Stats, non_archive: Stats, stale: u32, lines: u32) -> Stats {
    let render = after
        .render
        .wrapping_sub(before.render)
        .saturating_sub(non_archive.render);
    let compute = after
        .compute
        .wrapping_sub(before.compute)
        .saturating_sub(non_archive.compute);
    let mesh = after.mesh.wrapping_sub(before.mesh);
    let hits = after
        .hits
        .wrapping_sub(before.hits)
        .max(render.wrapping_add(compute).wrapping_add(mesh));
    Stats {
        lines,
        render,
        compute,
        mesh,
        fz: after.fz.wrapping_sub(before.fz),
        stale,
        hits,
    }
}
impl Plan {
    fn new(env: Hash) -> Self {
        Self {
            env,
            cached: 0,
            lines: 0,
            kept: array(),
            new_records: array(),
            scans: Vec::new(),
            non_archive: array(),
        }
    }

    fn scan(&mut self, ctl: &Control<'_>, paths: Id, user: Id, cap: i64) {
        // Keep the original first-match rule if warm_keys.bin contains
        // duplicate entries. Read ivars once, outside the inner path loop.
        let loaded = unsafe { (ctl.load)() };
        let mut records = Vec::new();
        for row in entries(loaded) {
            let mut rec = Record::default();
            unsafe { feo_m5_read_record(row, &mut rec) };
            if rec.env == self.env {
                records.push((row, rec));
            }
        }
        let mut ordered = entries(paths)
            .map(|p| {
                let own = !user.is_null() && send!(p,c"isEqualToString:",Id=>user;bool);
                (p, own)
            })
            .collect::<Vec<_>>();
        ordered.sort_by_key(|&(_, own)| own);
        let mut hashes = HashSet::with_capacity(ordered.len());
        let prior = array();
        let seed = array();
        let mut seen = Owned(null_mut());
        for (path, is_user) in ordered {
            let _pool = Pool::new();
            let raw = unsafe { pso_manifest_read_data(path) };
            if raw.is_null() {
                let name = utf8(path);
                unsafe {
                    dm_log(
                        c"[dm] [nvn-mtl] [RED] cannot read prewarm list: %s".as_ptr(),
                        name,
                    )
                };
                continue;
            }
            let fh = hash_bytes(raw);
            if !hashes.insert(fh) {
                continue;
            }
            let mut file = [0; 32];
            unsafe { (ctl.hash)(file.as_mut_ptr(), fh.as_ptr(), prior) };
            let data = send!(class!(c"NSData"),c"dataWithBytes:length:",*const u8=>fh.as_ptr(),usize=>32;Id);
            add(prior, data);
            if let Some((row, record)) = records.iter().find(|(_, r)| r.file == file)
                && unsafe { (ctl.verify)(*row) } != 0
            {
                self.cached += i64::from(record.stats.lines);
                ctl.credit(record.stats);
                if length(record.text) > 0 {
                    add(self.non_archive, record.text);
                }
                add(self.kept, *row);
                add(seed, raw);
                continue;
            }
            if seen.0.is_null() {
                seen = Owned::retain(unsafe { (ctl.seen)() });
            }
            if send!(seed,c"count";usize) > 0 {
                unsafe { (ctl.parse)(seed, null_mut(), 0, null_mut(), null_mut(), seen.0, 1) };
                send!(seed,c"removeAllObjects";());
            }
            let before = ctl.stale.load(SeqCst);
            let (mut lines, mut skipped) = (0, 0);
            let tasks = unsafe {
                (ctl.parse)(
                    single(raw),
                    single(path),
                    cap,
                    &mut lines,
                    &mut skipped,
                    seen.0,
                    0,
                )
            };
            let stale = ctl.stale.load(SeqCst).wrapping_sub(before) as u32;
            if lines > 0 {
                let scan = Scan {
                    file,
                    tasks: Owned::retain(tasks),
                    lines,
                    skipped,
                    stale,
                };
                if is_user {
                    self.scans.insert(0, scan);
                } else {
                    self.scans.push(scan);
                }
                self.lines += lines;
            } else if skipped == 0 {
                push_record(
                    self.new_records,
                    &Record {
                        env: self.env,
                        file,
                        stats: Stats {
                            stale,
                            ..Stats::default()
                        },
                        ..Record::default()
                    },
                );
            }
        }
        send!(seed,c"removeAllObjects";());
    }

    fn run_scan(&self, ctl: &Control<'_>, scan: Scan) {
        let _pool = Pool::new();
        let before = ctl.snapshot();
        let failed = ctl.failed.load(SeqCst);
        unsafe {
            (ctl.record_begin)();
            (ctl.run)(scan.tasks.0, ctl.progress)
        };
        drop(scan.tasks);
        let (mut uncacheable, mut uncaptured, mut text) = (0, 0, null_mut());
        let mut na = Stats::default();
        let keys = unsafe {
            (ctl.record_end)(
                &mut uncacheable,
                &mut uncaptured,
                &mut text,
                &mut na.lines,
                &mut na.render,
                &mut na.compute,
            )
        };
        let lines = (scan.lines as u32).saturating_sub(na.lines);
        if ctl.stopped()
            || scan.skipped != 0
            || ctl.capped.load(SeqCst) != 0
            || ctl.budget.load(SeqCst) != 0
            || ctl.failed.load(SeqCst) != failed
            || uncacheable != 0
            || uncaptured != 0
            || (length(keys) == 0 && (length(text) == 0 || lines != 0))
        {
            return;
        }
        let stats = delta(ctl.snapshot(), before, na, scan.stale, lines);
        let record = Record {
            env: self.env,
            file: scan.file,
            stats,
            keys: if length(keys) == 0 { null_mut() } else { keys },
            text: if length(text) == 0 { null_mut() } else { text },
        };
        push_record(self.new_records, &record);
    }

    fn run(&mut self, ctl: &Control<'_>, start: u64) {
        let (mut lines, mut skipped) = (0, 0);
        let na = if send!(self.non_archive,c"count";usize) > 0 {
            unsafe { (ctl.cached)(self.non_archive, null_mut(), 0, &mut lines, &mut skipped) }
        } else {
            null_mut()
        };
        self.lines += lines;
        if self.lines > 0 {
            unsafe {
                (ctl.begin)(ctl.progress, self.lines);
                (ctl.batch_begin)();
            }
            if lines > 0 {
                unsafe { (ctl.run)(na, ctl.progress) };
            }
            for scan in std::mem::take(&mut self.scans) {
                if ctl.stopped() {
                    break;
                }
                self.run_scan(ctl, scan);
            }
            unsafe {
                (ctl.batch_end)();
                (ctl.end)(ctl.progress, self.cached);
            }
        } else if self.cached != 0 {
            unsafe {
                dm_log(c"[dm] [nvn-mtl] pipeline prepare: %ld lines (0 shaders, %llu render pipelines, %llu compute pipelines) in %.2f s on %d workers before the first frame, progress screen not shown; bases 0 compiled, 0 from the archive, 0 reused; 0 specializations; archive compile-only: %llu indexed, 0 compiled (cached keys)".as_ptr(),
                self.cached,ctl.render.load(SeqCst),ctl.compute.load(SeqCst),now().wrapping_sub(start) as f64 / 1e9,(ctl.workers)(),ctl.hits.load(SeqCst));
            }
        } else {
            empty_list();
        }
    }

    fn save(&self, ctl: &Control<'_>) {
        if send!(self.new_records,c"count";usize) > 0 && !ctl.stopped() {
            send!(self.new_records,c"addObjectsFromArray:",Id=>self.kept;());
            unsafe { (ctl.save)(self.new_records) };
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_prepare_cache(
    ctl: &Control<'_>,
    paths: Id,
    user: Id,
    cap: i64,
    skipped: i32,
    env: *const Hash,
    start: u64,
) {
    let _pool = Pool::new();
    let plan = if let Some(hash) = unsafe { env.as_ref() } {
        let mut plan = Plan::new(*hash);
        plan.scan(ctl, paths, user, cap);
        plan.run(ctl, start);
        Some(plan)
    } else {
        ctl.uncached(paths, cap, skipped != 0);
        None
    };
    if ctl.stopped() {
        return;
    }
    unsafe { (ctl.finish)() };
    if let Some(plan) = plan {
        plan.save(ctl);
    }
    let _prebuild_pool = Pool::new();
    unsafe { (ctl.prebuild)() };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_and_subsequent_start_counts() {
        for n in 0..1024 {
            let before = Stats {
                render: 7,
                compute: 9,
                hits: 20,
                ..Stats::default()
            };
            let after = Stats {
                render: n + 7,
                compute: (n % 17) + 9,
                mesh: n % 11,
                hits: n + 20,
                ..Stats::default()
            };
            let na = Stats {
                render: n % 13,
                compute: n % 19,
                ..Stats::default()
            };
            let stats = delta(after, before, na, n % 4, n);
            assert_eq!(stats.render, n - (n % 13));
            assert_eq!(stats.compute, (n % 17).saturating_sub(n % 19));
            assert_eq!(stats.hits, n.max(stats.render + stats.compute + stats.mesh));
        }
    }
}
