// SPDX-License-Identifier: MIT
// Synthetic page tracker and replay callbacks for the NVN upload differential.
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[path = "../nvn_upload.rs"]
mod upload;

use core::{
    cell::RefCell,
    ffi::{CStr, c_char, c_void},
    ptr,
};
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::sync::mpsc;

const CELL: usize = 1 << 18;
const MIB: usize = 1 << 20;
const CAP: usize = 24 * MIB;

#[repr(C)]
#[derive(Clone, Copy)]
struct Sample {
    magic: u32,
    d: layout::TexDesc,
    mode: u32,
    size: u64,
    storage: [u64; 4],
    mem: usize,
    pool: usize,
    placement: [u64; 2],
    serial: u64,
}

type Pool = [u64; 5];

unsafe extern "C" {
    fn getpagesize() -> i32;

    fn ref_ft_add(t: *const Sample);
    fn ref_ft_del(serial: u64);
    fn ref_ft_drop_pool(pool: *const Pool);
    fn ref_ft_flush(mem: usize, size: u64);
    fn ref_fl_add(mem: usize, size: u64);
    fn ref_fl_drop(mem: usize, size: u64);
    fn ref_flushed(mem: usize, size: u64) -> i32;
    fn ref_written(t: *const Sample) -> i32;
    fn ref_tracked(serial: u64) -> i32;
    fn ref_poll();
    fn ref_reset();

    fn feo_nvn_ft_add(t: *const Sample);
    fn feo_nvn_ft_del(serial: u64);
    fn feo_nvn_ft_drop_pool(pool: *const Pool);
    fn feo_nvn_ft_flush(mem: usize, size: u64);
    fn feo_nvn_fl_add(mem: usize, size: u64);
    fn feo_nvn_fl_drop(mem: usize, size: u64);
    fn nvn_flushed(mem: usize, size: u64) -> i32;
    fn nvn_ft_written(t: *const Sample) -> i32;
    fn nvn_ft_tracked(serial: u64) -> i32;
    fn nvn_ft_poll();
    fn feo_nvn_reset_upload();
}

#[derive(Clone, Copy, Default)]
struct Api {
    port: bool,
}
impl Api {
    fn add(self, t: &Sample) {
        unsafe {
            if self.port {
                feo_nvn_ft_add(t)
            } else {
                ref_ft_add(t)
            }
        }
    }
    fn del(self, serial: u64) {
        unsafe {
            if self.port {
                feo_nvn_ft_del(serial)
            } else {
                ref_ft_del(serial)
            }
        }
    }
    fn drop_pool(self, pool: *const Pool) {
        unsafe {
            if self.port {
                feo_nvn_ft_drop_pool(pool)
            } else {
                ref_ft_drop_pool(pool)
            }
        }
    }
    fn flush(self, mem: usize, size: u64) {
        unsafe {
            if self.port {
                feo_nvn_ft_flush(mem, size)
            } else {
                ref_ft_flush(mem, size)
            }
        }
    }
    fn publish(self, mem: usize, size: u64) {
        unsafe {
            if self.port {
                feo_nvn_fl_add(mem, size)
            } else {
                ref_fl_add(mem, size)
            }
        }
    }
    fn remove(self, mem: usize, size: u64) {
        unsafe {
            if self.port {
                feo_nvn_fl_drop(mem, size)
            } else {
                ref_fl_drop(mem, size)
            }
        }
    }
    fn flushed(self, mem: usize, size: u64) {
        let r = unsafe {
            if self.port {
                nvn_flushed(mem, size)
            } else {
                ref_flushed(mem, size)
            }
        };
        record(Event::Result(r));
    }
    fn written(self, t: &Sample) {
        let r = unsafe {
            if self.port {
                nvn_ft_written(t)
            } else {
                ref_written(t)
            }
        };
        record(Event::Result(r));
    }
    fn tracked(self, serial: u64) {
        let r = unsafe {
            if self.port {
                nvn_ft_tracked(serial)
            } else {
                ref_tracked(serial)
            }
        };
        record(Event::Result(r));
    }
    fn poll(self) {
        unsafe { if self.port { nvn_ft_poll() } else { ref_poll() } }
    }
    fn reset(self) {
        unsafe {
            if self.port {
                feo_nvn_reset_upload()
            } else {
                ref_reset()
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Event {
    Clock(u64),
    Log(u64),
    Take(u64, usize),
    Protect(usize, usize),
    Lookup(usize, usize),
    Since(usize, usize, usize, u64),
    Pending(usize, u64),
    Wait(u64),
    Callback(bool, [u64; 16], i32),
    Result(i32),
    Message(String),
}

#[derive(Default)]
struct Host {
    api: Api,
    page: usize,
    events: Vec<Event>,
    pages: Vec<usize>,
    touched: Vec<usize>,
    no_span: bool,
    pending: bool,
    reply: i32,
    on_wait: i32,
    rotate: bool,
    reenter: u64,
    race: Option<usize>,
    gate: Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>,
}
impl Host {
    fn write(&mut self, addr: usize, logged: bool) {
        let p = ptr::with_exposed_provenance_mut::<u8>(addr);
        unsafe {
            *p ^= 0xa5;
        }
        self.touched.push(addr);
        if logged {
            self.pages.push(addr & !(self.page - 1));
        }
    }
}

thread_local! {
    static HOST: RefCell<Host> = RefCell::default();
}
fn host<R>(f: impl FnOnce(&mut Host) -> R) -> R {
    HOST.with_borrow_mut(f)
}
fn record(event: Event) {
    host(|h| h.events.push(event));
}
fn write(addr: usize) {
    host(|h| h.write(addr, true));
}

#[unsafe(no_mangle)]
unsafe extern "C" fn capture_message(text: *const c_char) {
    record(Event::Message(
        unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned(),
    ));
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_now() -> u64 {
    let now = host(|h| h.pages.len() as u64 + 1);
    record(Event::Clock(now));
    now
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_log_now() -> u64 {
    let log = host(|h| h.pages.len() as u64);
    record(Event::Log(log));
    log
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_log_take(cursor: *mut u64, pages: *mut usize, max: usize) -> i32 {
    let from = unsafe { *cursor };
    record(Event::Take(from, max));
    host(|h| {
        let log = &h.pages[from as usize..];
        unsafe { *cursor = h.pages.len() as u64 };
        if log.len() > max {
            return -1;
        }
        unsafe {
            ptr::copy_nonoverlapping(log.as_ptr(), pages, log.len());
        }
        log.len() as i32
    })
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_protect(mem: usize, size: usize) {
    record(Event::Protect(mem, size));
    host(|h| {
        if let Some(addr) = h.race.take() {
            h.write(addr, true);
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_span(mem: usize, size: usize) -> *const c_void {
    record(Event::Lookup(mem, size));
    host(|h| {
        if h.no_span {
            ptr::null()
        } else {
            ptr::with_exposed_provenance(mem)
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_since_span(
    span: *const c_void,
    mem: usize,
    size: usize,
    stamp: u64,
) -> i32 {
    record(Event::Since(span.addr(), mem, size, stamp));
    host(|h| {
        i32::from(
            h.pages[stamp as usize - 1..]
                .iter()
                .any(|&p| p < mem + size && mem < p + h.page),
        )
    })
}

#[unsafe(no_mangle)]
extern "C" fn mtl_gpu_write_pending_range(mem: u64, size: u64) -> i32 {
    record(Event::Pending(mem as usize, size));
    host(|h| i32::from(h.pending))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_write_wait_tex(t: *const Sample) {
    record(Event::Wait(unsafe { (*t).serial }));
    host(|h| {
        h.pending = false;
        h.reply = h.on_wait;
    });
}

fn replay(t: &Sample, flush: bool) -> i32 {
    let (api, reply, remove) = host(|h| {
        let reply = if h.rotate {
            (h.reply + (t.serial % 5) as i32) % 5
        } else {
            h.reply
        };
        (h.api, reply, core::mem::take(&mut h.reenter))
    });
    // The renderer may reacquire the registry while resolving a texture.
    if let Some((start, finished)) = host(|h| h.gate.take()) {
        start.send(()).unwrap();
        assert_eq!(
            finished.recv_timeout(std::time::Duration::from_millis(2)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        api.tracked(t.serial);
    }
    api.tracked(t.serial);
    if remove != 0 {
        api.del(remove);
    }
    // Sample has no padding and the complete object is initialized here.
    let bytes = unsafe { ptr::from_ref(t).cast::<[u64; 16]>().read() };
    record(Event::Callback(flush, bytes, reply));
    reply
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_cpu_rewritten(t: *const Sample) -> i32 {
    replay(unsafe { &*t }, false)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_cpu_flushed(t: *const Sample) -> i32 {
    replay(unsafe { &*t }, true)
}

struct Round<'a> {
    base: usize,
    page: usize,
    pools: &'a [Pool; 4],
    seed: usize,
    api: Api,
}

impl Round<'_> {
    fn sample(&self, id: usize, offset: usize, bytes: usize) -> Sample {
        let seed = self.seed;
        assert!(offset + bytes < CAP);
        Sample {
            magic: 0x584554,
            d: layout::TexDesc {
                target: 1,
                format: (seed % 48 + 1) as i32,
                flags: [0, 4, 8, 12][seed % 4],
                samples: (seed % 2) as i32,
                width: (16 + seed * 3) as u32,
                height: (seed + 1) as u32,
                depth: (id % 7 + 1) as u32,
                levels: (id % 8 + 1) as u32,
                ..layout::TexDesc::default()
            },
            mode: 0x87654300,
            size: bytes as u64,
            storage: [1, 2, 3, 4],
            mem: self.base + offset,
            pool: ptr::from_ref(&self.pools[id & 1]).expose_provenance(),
            placement: [offset as u64, seed as u64],
            serial: ((seed as u64 + 1) << 36) + id as u64,
        }
    }

    fn ranges(&self) {
        let a = self.base + self.seed;
        let api = self.api;
        api.publish(0, 22);
        api.publish(a, 0);
        // Many distinct ranges, then bridge neighboring intervals and split
        // a pool out of the interior, including an exact endpoint.
        for i in 0..275 {
            api.publish(a + i * 64, 32);
        }
        api.publish(a + 32, 96);
        api.publish(a + 64, 8);
        api.remove(a + 30, 80);
        for i in [0, 29, 30, 32, 64, 109, 110, 127, 128, 159, 160] {
            api.flushed(a + i, 1);
            api.flushed(a + i, 0);
        }
        let mut state = self.seed as u32 + 1;
        for _ in 0..160 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let p = a + (state as usize >> 10) % 18000;
            let n = (state % 175) as u64;
            if state & 1 == 0 {
                api.publish(p, n);
            } else {
                api.remove(p, n);
            }
            api.flushed(p, n);
            api.flushed(p - 1, 1);
            api.flushed(p + n as usize, 1);
        }
        api.publish(a, 18000);
        api.remove(a + 100, 17800);
        api.flushed(a + 100, 17800);
        api.reset();
        api.flushed(a, 18000);
    }

    fn eligibility(&self) {
        let api = self.api;
        for id in 0..24 {
            let mut t = self.sample(id, id * self.page + self.seed, 512 + self.seed);
            match id {
                0 => t.mem = 0,
                1 => t.size = 0,
                2 => t.pool = 0,
                3 => t.pool = ptr::from_ref(&self.pools[2]).expose_provenance(),
                4 => t.pool = ptr::from_ref(&self.pools[3]).expose_provenance(),
                5 => t.mode |= 1,
                6 => t.d.target = 10,
                7 => t.d.samples = 2,
                8..=13 => t.d.format = (id + 0x31 - 8) as i32,
                14..=17 => t.d.flags = [1, 2, 16, 64][id - 14],
                18 => t.d.format = 0x37,
                19 => t.serial = 0,
                _ => (),
            }
            api.add(&t);
            api.tracked(t.serial);
            if id % 3 == 0 {
                api.del(t.serial);
            }
            api.tracked(t.serial);
        }
        api.drop_pool(ptr::null());
        api.flush(0, 1);
        api.flush(self.base, 0);
        self.clear();
    }

    fn clear(&self) {
        for p in self.pools {
            self.api.drop_pool(p);
        }
        self.api.poll();
        self.api.reset();
        host(|h| {
            h.pages.clear();
            h.reply = 0;
            h.pending = false;
            h.no_span = false;
            h.reenter = 0;
            h.rotate = false;
            h.race = None;
        });
    }

    fn first_use(&self) {
        let api = self.api;
        let mut t = self.sample(41, CELL + self.seed, 4 * self.page + self.seed);
        api.add(&t);
        api.written(&t);
        t.d.width += 1;
        t.placement[0] ^= 0xff;
        write(t.mem + self.page);
        host(|h| {
            h.reply = (self.seed % 5) as i32;
            h.on_wait = (self.seed / 5 % 5) as i32;
            if self.seed.is_multiple_of(13) {
                h.reenter = t.serial;
            }
        });
        api.written(&t);
        api.tracked(t.serial);
        host(|h| h.pending = true);
        api.poll();
        host(|h| {
            h.pending = false;
            h.reply = 0;
        });
        api.poll();
        api.tracked(t.serial);
        self.clear();
    }

    fn edges(&self) {
        let api = self.api;
        let shift = 1 + self.seed;
        let small = self.seed.is_multiple_of(2);
        let bytes = if small {
            self.page / 2
        } else {
            3 * self.page + 71
        };
        let t = self.sample(52, 2 * CELL + shift, bytes);
        api.add(&t);
        api.poll();
        api.poll();
        // Force demotion of both edge slices with neighbor-only faults.
        for _ in 0..2 {
            write(t.mem - 1);
            write(t.mem + bytes);
            api.poll();
        }
        let at = if self.seed % 4 < 2 {
            t.mem
        } else {
            t.mem + bytes - 1
        };
        host(|h| {
            h.write(at, false);
            h.reply = 4;
        });
        api.poll();
        host(|h| h.pending = true);
        api.poll();
        host(|h| {
            h.pending = false;
            h.reply = 2;
        });
        api.poll();
        api.tracked(t.serial);
        write(at);
        api.poll();
        if !small {
            write(t.mem + self.page);
        }
        host(|h| h.reply = 0);
        api.poll();
        api.tracked(t.serial);
        self.clear();

        // Race a CPU write with the protection step, or hold an overlapping
        // GPU write while the tracker sees unchanged bytes on a shared page.
        api.add(&t);
        write(t.mem - 1);
        host(|h| {
            if self.seed.is_multiple_of(3) {
                h.pending = true;
            } else {
                h.race = Some(if small { t.mem } else { t.mem + self.page });
            }
            h.reply = 3;
        });
        api.poll();
        api.written(&t);
        self.clear();
    }

    fn rotation(&self) {
        let api = self.api;
        let mut items = Vec::new();
        for id in 0..22 {
            let t = self.sample(
                100 + id,
                CELL + self.page * id + 5 + self.seed,
                self.page - 300,
            );
            api.add(&t);
            items.push(t);
        }
        for _ in 0..2 {
            for t in &items {
                write(t.mem - 1);
            }
            api.poll();
        }
        host(|h| {
            for t in &items {
                h.write(t.mem + self.seed, false);
            }
        });
        for _ in 0..8 {
            api.poll();
        }
        for t in &items {
            api.tracked(t.serial);
        }
        self.clear();
    }

    fn batch(&self) {
        let api = self.api;
        let mut items = Vec::new();
        // Each long alias exceeds the 16 MiB indexing threshold. Together
        // they exceed the poll budget and force a second overflow scan.
        for id in 0..10 {
            let t = self.sample(200 + id, self.seed + self.page * id, 17 * MIB + id);
            api.add(&t);
            items.push(t);
        }
        for id in 0..84 {
            host(|h| h.no_span = id % 11 == 0);
            let at = 2 * CELL - self.page + self.seed + 13 * id;
            let t = self.sample(250 + id, at, 3 * self.page + id);
            api.add(&t);
            items.push(t);
        }
        for i in (0..items.len()).step_by(9) {
            api.del(items[i].serial);
        }
        host(|h| {
            h.rotate = true;
            h.reply = (self.seed % 5) as i32;
            h.no_span = false;
            h.reenter = items[4].serial;
        });
        for off in [3 * CELL, 2 * CELL, 2 * CELL, CELL] {
            write(self.base + off);
        }
        if self.seed.is_multiple_of(2) {
            for _ in 0..513 {
                write(self.base + CELL);
            }
        }
        api.poll();
        write(self.base + 2 * CELL + self.page);
        api.poll();
        host(|h| h.pending = true);
        api.poll();
        host(|h| {
            h.pending = false;
            h.reply = (h.reply + 3) % 5;
        });
        api.poll();
        host(|h| h.reenter = items[33].serial);
        api.flush(self.base + 2 * CELL, 128);
        for t in &items {
            api.tracked(t.serial);
        }
        api.drop_pool(&self.pools[self.seed & 1]);
        for t in &items {
            api.tracked(t.serial);
        }
        self.clear();
    }

    // Try to finalize the pool from a second thread inside each out-of-lock
    // replay path. The registry is queryable but the pool must remain live.
    fn finalize_during_replay(&self) {
        if self.seed >= 3 {
            return;
        }
        let t = self.sample(320, 5 * CELL, 2 * self.page);
        let pool = &self.pools[0];
        let api = self.api;
        api.add(&t);
        write(t.mem + 3);
        std::thread::scope(|scope| {
            let (kick, start) = mpsc::sync_channel(0);
            let (finished, done) = mpsc::channel();
            host(|h| {
                h.reply = 3;
                h.gate = Some((kick, done));
            });
            scope.spawn(move || {
                if start.recv().is_ok() {
                    api.drop_pool(pool);
                    let _ = finished.send(());
                }
            });
            match self.seed {
                0 => api.poll(),
                1 => api.written(&t),
                _ => api.flush(t.mem, 16),
            }
            // Disabled upload modes skip the callback.
            host(|h| h.gate = None);
        });
        api.tracked(t.serial);
        self.clear();
    }

    fn run(&self) -> Vec<Event> {
        host(|h| {
            *h = Host {
                api: self.api,
                page: self.page,
                ..Host::default()
            }
        });
        self.ranges();
        self.eligibility();
        self.first_use();
        self.edges();
        self.rotation();
        self.batch();
        self.finalize_during_replay();
        host(|h| {
            for &addr in &h.touched {
                unsafe { ptr::with_exposed_provenance_mut::<u8>(addr).write(0) };
            }
            core::mem::take(&mut h.events)
        })
    }
}

#[unsafe(no_mangle)]
extern "C" fn verify_upload() {
    let page = unsafe { getpagesize() } as usize;
    let layout = Layout::from_size_align(CAP, CELL).unwrap();
    let ptr = unsafe { alloc_zeroed(layout) };
    assert!(!ptr.is_null());
    let base = ptr.expose_provenance();
    let mut pools = [[0; 5]; 4];
    pools[2][0] = 1 << 32;
    pools[3][3] = base as u64;
    let mut total = 0;
    for seed in 0..256 {
        let run = |port| {
            Round {
                base,
                page,
                pools: &pools,
                seed,
                api: Api { port },
            }
            .run()
        };
        let expected = run(false);
        let got = run(true);
        for (i, (a, b)) in expected.iter().zip(&got).enumerate() {
            assert_eq!(a, b, "seed {seed}, event {i}");
        }
        assert_eq!(expected.len(), got.len(), "seed {seed}");
        total += got.len();
    }
    unsafe { dealloc(ptr, layout) };
    println!(
        "NVN upload matched 256 rounds of ranges, lifecycle, first use, shared edges, rotation and batch polls ({total} events)"
    );
}
