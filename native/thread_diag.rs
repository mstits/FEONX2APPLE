// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! macOS thread census, power reports, hitch sampler and crash diagnostics.
//! Derived from dm/host/hle_thread.c. The crash path cannot wait for G.
use super::*;
use std::{
    ffi::CStr,
    mem::offset_of,
    sync::atomic::Ordering::{Relaxed, SeqCst},
};

#[unsafe(no_mangle)]
static dm_present_ns: AtomicU64 = AtomicU64::new(0);

// Darwin arm64 thread_info and thread_get_state count 32-bit words.
#[repr(C)]
#[derive(Default)]
struct BasicInfo {
    user_sec: i32,
    user_us: i32,
    system_sec: i32,
    system_us: i32,
    usage: i32,
    policy: i32,
    state: i32,
    rest: [i32; 3],
}

#[repr(C)]
struct ExtendedInfo {
    time: [u64; 2],
    usage: i32,
    policy: i32,
    state: i32,
    rest: [i32; 5],
    name: [c_char; 64],
}

#[repr(C)]
#[derive(Default)]
struct Registers {
    x: [u64; 29],
    fp: u64,
    lr: u64,
    sp: u64,
    pc: u64,
    flags: u64,
}

#[repr(C)]
#[derive(Default)]
struct DlInfo {
    file: Text,
    base: Ptr,
    symbol: Text,
    address: Ptr,
}

// Only module_t's immutable prefix is used.
#[repr(C)]
struct Image {
    name: [c_char; 16],
    dir: Text,
    base: u64,
    span: [u64; 4],
    text_end: u64,
}

const _: () = {
    assert!(size_of::<BasicInfo>() == 40 && offset_of!(BasicInfo, state) == 24);
    assert!(size_of::<ExtendedInfo>() == 112 && offset_of!(ExtendedInfo, name) == 48);
    assert!(size_of::<Registers>() == 272 && offset_of!(Registers, pc) == 256);
    assert!(offset_of!(Image, base) == 24 && offset_of!(Image, text_end) == 64);
};

unsafe extern "C" {
    static mut g_t0_ns: u64;
    static __stderrp: Ptr;
    static vm_page_size: u64;
    static mach_task_self_: u32;
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
    fn pthread_detach(thread: Ptr) -> i32;
    fn fprintf(stream: Ptr, format: Text, ...) -> i32;
    fn dladdr(address: Ptr, info: *mut DlInfo) -> i32;
    fn task_threads(task: u32, threads: *mut *mut u32, count: *mut u32) -> i32;
    fn mach_thread_self() -> u32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
    fn vm_deallocate(task: u32, addr: usize, size: usize) -> i32;
}

fn module(addr: u64) -> Option<&'static Image> {
    // The loader keeps these immutable fields alive for the process lifetime.
    unsafe { module_of(addr as *const c_void).cast::<Image>().as_ref() }
}

fn location(addr: u64) -> (Text, u64) {
    module(addr).map_or((c"?".as_ptr(), addr), |m| {
        (m.name.as_ptr(), addr.wrapping_sub(m.base))
    })
}

fn lookup(pc: u64, frame: usize) -> DlInfo {
    let mut info = DlInfo::default();
    // Return addresses at symbol boundaries belong to the preceding instruction.
    let addr = pc.saturating_sub(u64::from(frame != 0));
    if unsafe { dladdr(addr as Ptr, &mut info) } == 0 {
        DlInfo::default()
    } else {
        info
    }
}

impl DlInfo {
    fn has_symbol(&self) -> bool {
        !self.symbol.is_null() && unsafe { CStr::from_ptr(self.symbol) } != c"<redacted>"
    }
    fn image(&self) -> Option<Text> {
        if self.file.is_null() {
            return None;
        }
        let path = unsafe { CStr::from_ptr(self.file) }.to_bytes();
        if path.is_empty() {
            return None;
        }
        let pos = path
            .iter()
            .rposition(|&c| c == b'/')
            .filter(|&i| i + 1 < path.len());
        Some(self.file.wrapping_add(pos.map_or(0, |i| i + 1)))
    }
}

// C strings may contain non-UTF-8 names. Use Darwin's printf rounding and
// never advance past the end after snprintf reports a truncated write.
struct Buffer {
    ptr: *mut c_char,
    cap: usize,
    len: usize,
}

impl Buffer {
    fn advance(&mut self, n: i32) {
        self.len = self.len.saturating_add(n.max(0) as usize);
    }
    fn new(dst: &mut [c_char]) -> Self {
        Self {
            ptr: dst.as_mut_ptr(),
            cap: dst.len(),
            len: 0,
        }
    }
    fn remaining(&self) -> usize {
        self.cap.saturating_sub(self.len)
    }
}

macro_rules! append {
    ($buf:ident, $fmt:expr $(, $arg:expr)* $(,)?) => {{
        if $buf.len < $buf.cap {
            let n = snprintf($buf.ptr.add($buf.len), $buf.remaining(), $fmt.as_ptr() $(, $arg)*);
            $buf.advance(n);
        }
    }};
}

unsafe fn read_at(addr: u64, out: usize, n: usize) -> bool {
    let mut got = 0;
    unsafe { vm_read_overwrite(mach_task_self_, addr as usize, n, out, &mut got) == 0 && got == n }
}

fn read_words<const N: usize>(addr: u64, out: &mut [u64; N]) -> bool {
    unsafe { read_at(addr, out.as_mut_ptr() as usize, size_of_val(out)) }
}

fn frame(fp: u64) -> Option<(u64, u64)> {
    let mut pair = [0u64; 2];
    (fp != 0 && read_words(fp, &mut pair)).then_some((pair[0], pair[1]))
}

fn basic_info(port: u32) -> Option<BasicInfo> {
    let mut info = BasicInfo::default();
    let mut count = (size_of::<BasicInfo>() / 4) as u32;
    (unsafe { thread_info(port, 3, (&raw mut info).cast(), &mut count) } == 0).then_some(info)
}

// Only Mach calls and memory accesses are safe between suspend and resume.
// A sampled thread may hold the allocator, loader or stdio locks.
fn sample(port: u32, inspect: impl FnOnce(&Registers)) -> bool {
    let mut state = Registers::default();
    let mut count = (size_of::<Registers>() / 4) as u32;
    unsafe {
        if thread_suspend(port) != 0 {
            return false;
        }
        if thread_get_state(port, 6, (&raw mut state).cast(), &mut count) == 0 {
            inspect(&state);
        }
        thread_resume(port);
    }
    true
}

fn other_ports(me: u32, mut visit: impl FnMut(u32)) {
    let mut ports = std::ptr::null_mut();
    let mut count = 0;
    unsafe {
        if task_threads(mach_task_self_, &mut ports, &mut count) != 0 {
            return;
        }
        for i in 0..count as usize {
            let port = *ports.add(i);
            if port != me {
                visit(port);
            }
            mach_port_deallocate(mach_task_self_, port);
        }
        vm_deallocate(
            mach_task_self_,
            ports as usize,
            count as usize * size_of::<u32>(),
        );
    }
}

pub(super) unsafe fn thr_name(t: *mut Thread, name: *mut c_char, n: usize) -> Text {
    unsafe {
        if (*t).arg == 0 {
            return if (*t).handle == 0x1001 {
                c"main thread"
            } else {
                c"?"
            }
            .as_ptr();
        }
        // The SDK's ThreadType stores its external name pointer at 0x1a0.
        let mut ptr = [0u64];
        if n == 0
            || !read_words((*t).arg.wrapping_add(0x1a0), &mut ptr)
            || ptr[0] == 0
            || !read_at(ptr[0], name as usize, n - 1)
        {
            return c"?".as_ptr();
        }
        *name.add(n - 1) = 0;
        name
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn thr_list(out: *mut Ptr, max: i32) -> i32 {
    let mut n = 0;
    unsafe {
        g_lock();
        let mut t = ALL;
        while !t.is_null() && n < max {
            if (*t).exited == 0 && (*t).started != 0 {
                *out.add(n as usize) = (*t).pt;
                n += 1;
            }
            t = (*t).all;
        }
        g_unlock();
    }
    n
}

#[unsafe(no_mangle)]
unsafe extern "C" fn thr_counts(handles: *mut i32, live: *mut i32, objs: *mut i32) {
    unsafe {
        g_lock();
        let nh = (1..MAX_H).filter(|&i| HANDLES[i].kind != O_FREE).count();
        let (mut nl, mut no) = (0, 0);
        let mut t = ALL;
        while !t.is_null() {
            no += 1;
            nl += i32::from((*t).started != 0 && (*t).exited == 0);
            t = (*t).all;
        }
        g_unlock();
        *handles = nh as i32;
        *live = nl;
        *objs = no;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn thr_limit_used() -> i32 {
    let mut n = 0;
    unsafe {
        g_lock();
        let mut t = ALL;
        while !t.is_null() {
            n += i32::from((*t).exited == 0 && (*t).host_owned.load(Relaxed) == 0);
            t = (*t).all;
        }
        g_unlock();
    }
    n
}

#[unsafe(no_mangle)]
unsafe extern "C" fn thr_name_of(pt: Ptr, out: *mut c_char, n: usize) -> i32 {
    unsafe {
        g_lock();
        let mut t = ALL;
        while !t.is_null() {
            if (*t).pt == pt && (*t).exited == 0 {
                let mut name = [0; 64];
                snprintf(
                    out,
                    n,
                    c"%#x %s".as_ptr(),
                    (*t).handle,
                    thr_name(t, name.as_mut_ptr(), name.len()),
                );
                break;
            }
            t = (*t).all;
        }
        g_unlock();
        i32::from(!t.is_null())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn thr_cur_handle() -> u32 {
    // Also called by signal handlers. Read only pthread-specific storage.
    unsafe {
        let t = current();
        if t.is_null() { 0 } else { (*t).handle }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn thr_find_by_name(name: Text, out: *mut Ptr) -> i32 {
    unsafe {
        let wanted = CStr::from_ptr(name);
        let mut buf = [0; 32];
        g_lock();
        let mut t = ALL;
        while !t.is_null() {
            if (*t).exited == 0
                && CStr::from_ptr(thr_name(t, buf.as_mut_ptr(), buf.len())) == wanted
            {
                *out = (*t).pt;
                break;
            }
            t = (*t).all;
        }
        g_unlock();
        i32::from(!t.is_null())
    }
}

// Statistics reset against each thread's own baseline even when the caller
// requests no text. A tie keeps the order in the all-threads list.
fn delta(current: &AtomicU64, seen: &mut u64) -> u64 {
    // The spin counter publishes its most recent module and site with Release.
    let value = current.load(Acquire);
    value.wrapping_sub(std::mem::replace(seen, value))
}

#[derive(Clone, Copy, Default)]
struct Yields {
    thread: T,
    yields: u64,
    backoff: u64,
    clock: u64,
    predicted: u64,
    spin: u64,
}

impl Yields {
    fn rank(self) -> u64 {
        self.yields.wrapping_add(self.spin)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_yield_top(out: *mut c_char, cap: usize) {
    let mut top = [Yields::default(); 2];
    let (mut polled, mut slept) = (0u64, 0u64);
    let mut b = Buffer {
        ptr: out,
        cap,
        len: 0,
    };
    unsafe {
        g_lock();
        let mut t = ALL;
        while !t.is_null() {
            polled = polled.wrapping_add(delta(&(*t).nlspin, &mut (*t).nlspin_seen));
            slept = slept.wrapping_add(delta(&(*t).nlspin_lost, &mut (*t).nlspin_lost_seen));
            let item = Yields {
                thread: t,
                yields: delta(&(*t).nyield, &mut (*t).nyield_seen),
                backoff: delta(&(*t).nbackoff, &mut (*t).nbackoff_seen),
                clock: delta(&(*t).nclkyield, &mut (*t).nclkyield_seen),
                predicted: delta(&(*t).ncwpred, &mut (*t).ncwpred_seen),
                spin: delta(&(*t).nspin, &mut (*t).nspin_seen),
            };
            if item.rank() > top[0].rank() {
                top = [item, top[0]];
            } else if item.rank() > top[1].rank() {
                top[1] = item;
            }
            t = (*t).all;
        }
        for item in top {
            let t = item.thread;
            if t.is_null() || b.remaining() == 0 {
                break;
            }
            let mut name = [0; 32];
            let sep = if b.len == 0 { c"" } else { c", " };
            append!(
                b,
                c"%s%#x '%s' %llu times (back-off sleeps %llu",
                sep.as_ptr(),
                (*t).handle,
                thr_name(t, name.as_mut_ptr(), name.len()),
                item.yields,
                item.backoff
            );
            if item.clock != 0 {
                append!(
                    b,
                    c"; clock waits %llu, %llu of them slept to a predicted end",
                    item.clock,
                    item.predicted
                );
            }
            if item.spin != 0 {
                let site = (*t).spin_mod.load(Relaxed);
                append!(
                    b,
                    c"; spin passes %llu, last at %s+%#llx",
                    item.spin,
                    if site.is_null() {
                        c"?".as_ptr()
                    } else {
                        site.cast_const()
                    },
                    (*t).spin_site.load(Relaxed)
                );
            }
            append!(b, c")");
        }
        g_unlock();
        if b.len == 0 {
            append!(b, c"none");
        }
        if polled != 0 || slept != 0 {
            append!(
                b,
                c"; contended locks polled free %llu, slept after the poll %llu",
                polled,
                slept
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_cpu(out: *mut c_char, cap: usize, secs: f64) {
    let mut top = [(null_mut::<Thread>(), 0.0); 3];
    let mut band = [0.0; 3];
    let mut b = Buffer {
        ptr: out,
        cap,
        len: 0,
    };
    unsafe {
        g_lock();
        let mut t = ALL;
        while !t.is_null() {
            if (*t).mport != 0
                && (*t).exited == 0
                && let Some(info) = basic_info((*t).mport)
            {
                let us = (info.user_sec.wrapping_add(info.system_sec) as u64)
                    .wrapping_mul(1_000_000)
                    .wrapping_add(info.user_us.wrapping_add(info.system_us) as u64);
                let prev = std::mem::replace(&mut (*t).cpu_seen_us, us);
                let ms = if prev != 0 && us > prev {
                    (us - prev) as f64 / 1e3 / secs
                } else {
                    0.0
                };
                band[match (*t).prio {
                    ..=44 => 0,
                    45..=59 => 1,
                    _ => 2,
                }] += ms;
                if let Some(i) = top.iter().position(|&(_, v)| ms > v) {
                    top[i..].rotate_right(1);
                    top[i] = (t, ms);
                }
            }
            t = (*t).all;
        }
        append!(
            b,
            c"by guest priority ≤44 %.0f / 45–59 %.0f / ≥60 %.0f ms/s; top: ",
            band[0],
            band[1],
            band[2]
        );
        if top[0].0.is_null() {
            append!(b, c"none");
        }
        for (i, (t, ms)) in top.into_iter().enumerate() {
            if t.is_null() || b.remaining() == 0 {
                break;
            }
            let mut name = [0; 32];
            let sep = if i == 0 { c"" } else { c", " };
            let host = if (*t).host_owned.load(Relaxed) != 0 {
                c" (host-created)"
            } else {
                c""
            };
            append!(
                b,
                c"%s%#x '%s' priority %d %.0f ms/s%s",
                sep.as_ptr(),
                (*t).handle,
                thr_name(t, name.as_mut_ptr(), name.len()),
                (*t).prio,
                ms,
                host.as_ptr()
            );
        }
        g_unlock();
    }
}

fn wait_name(kind: i32, brief: bool) -> Text {
    match kind & 7 {
        0 if brief => c"run",
        0 => c"running/not waiting",
        1 => c"mutex",
        2 => c"condvar",
        3 => c"address",
        4 if brief => c"sync",
        4 => c"sync object",
        _ => c"?",
    }
    .as_ptr()
}

// Snapshots hold all data needed for formatting. Thread objects may leave
// the registry immediately after G is released.
struct Hitch {
    handle: u32,
    svc: i32,
    prio: i32,
    core: i32,
    mask: u64,
    kind: i32,
    addr: u64,
    key: u64,
    lr: u64,
    sleeping: bool,
    work: bool,
    state: i32,
    name: [c_char; 48],
    x: [u64; 10],
    pc: [u64; 24],
    len: usize,
}

impl Hitch {
    unsafe fn grab(t: T) -> Self {
        unsafe {
            let mut h = Self {
                handle: (*t).handle,
                svc: (*t).last_svc.load(Relaxed),
                prio: (*t).prio,
                core: (*t).core.load(Relaxed),
                mask: (*t).mask.load(Relaxed),
                kind: (*t).wkind,
                addr: (*t).waddr,
                key: (*t).wkey,
                lr: (*t).last_lr.load(Relaxed),
                sleeping: (*t).sleeping.load(SeqCst) != 0,
                work: !(*t).host_work.is_null() && (*(*t).host_work).load(SeqCst) != 0,
                state: -1,
                name: [0; 48],
                x: [0; 10],
                pc: [0; 24],
                len: 0,
            };
            let mut name = [0; 48];
            snprintf(
                h.name.as_mut_ptr(),
                h.name.len(),
                c"%s".as_ptr(),
                thr_name(t, name.as_mut_ptr(), name.len()),
            );
            let port = (*t).mport;
            if port != 0 {
                h.state = basic_info(port).map_or(-1, |info| info.state);
                sample(port, |s| {
                    h.x[..3].copy_from_slice(&s.x[..3]);
                    h.x[3..].copy_from_slice(&s.x[19..=25]);
                    h.pc[..2].copy_from_slice(&[s.pc, s.lr]);
                    h.len = 2;
                    let mut fp = s.fp;
                    while h.len < h.pc.len() {
                        let Some((next, ret)) = frame(fp) else { break };
                        h.pc[h.len] = ret;
                        h.len += 1;
                        fp = next;
                    }
                });
            }
            h
        }
    }

    fn log(&self) {
        let mut bytes = [0; 900];
        let mut b = Buffer::new(&mut bytes);
        unsafe {
            if self.len != 0 && module(self.pc[0]).is_some() {
                append!(
                    b,
                    c" [x0=%#llx x1=%#llx x2=%#llx",
                    self.x[0],
                    self.x[1],
                    self.x[2]
                );
                for (i, &x) in self.x[3..].iter().enumerate() {
                    append!(b, c" x%d=%#llx", 19 + i as i32, x);
                }
                append!(b, c"]");
            }
            let mut guests = 0;
            for (k, &pc) in self.pc[..self.len].iter().enumerate() {
                if guests == 8 || b.remaining() <= 80 {
                    break;
                }
                if let Some(m) = module(pc) {
                    append!(b, c" %s+%#llx", m.name.as_ptr(), pc.wrapping_sub(m.base));
                    guests += 1;
                } else if k <= 5 {
                    let info = lookup(pc, k);
                    if info.symbol.is_null() {
                        append!(b, c" %#llx", pc);
                    } else {
                        append!(b, c" %s", info.symbol);
                    }
                }
            }
            let (name, offset) = location(self.lr);
            dm_log(c"[dm]   %#x '%s' prio %d core %d mask %#llx %s %#llx/%#llx%s%s state %d svc %#x lr=%s+%#llx at:%s".as_ptr(),
                self.handle,self.name.as_ptr(),self.prio,self.core,self.mask,wait_name(self.kind,true),
                self.addr,self.key,if self.sleeping {c" sleeping"} else {c""}.as_ptr(),
                if self.work {c" host-work"} else {c""}.as_ptr(),self.state,self.svc,name,offset,bytes.as_ptr());
        }
    }
}

struct HostHitch {
    name: [c_char; 64],
    port: u32,
    state: i32,
    tid: u64,
    pc: [u64; 56],
    len: usize,
}

impl HostHitch {
    fn grab(port: u32) -> Option<Self> {
        let mut h = Self {
            name: [0; 64],
            port,
            state: -1,
            tid: 0,
            pc: [0; 56],
            len: 0,
        };
        unsafe {
            let mut info: ExtendedInfo = std::mem::zeroed();
            let mut n = (size_of::<ExtendedInfo>() / 4) as u32;
            if thread_info(port, 5, (&raw mut info).cast(), &mut n) == 0 {
                h.name = info.name;
                h.name[63] = 0;
                h.state = info.state;
            }
            let mut id = [0u64; 3];
            n = 6;
            if thread_info(port, 4, id.as_mut_ptr().cast(), &mut n) == 0 {
                h.tid = id[0];
            }
        }
        sample(port, |s| {
            h.pc[0] = s.pc;
            h.len = 1;
            if s.lr != 0 {
                h.pc[1] = s.lr;
                h.len = 2;
            }
            let mut fp = s.fp;
            let mut previous = s.lr;
            while h.len < h.pc.len() {
                let Some((next, ret)) = frame(fp) else { break };
                if next <= fp {
                    break;
                }
                if ret != 0 && ret != previous {
                    h.pc[h.len] = ret;
                    h.len += 1;
                }
                // Only the first frame can duplicate the live LR.
                previous = 0;
                fp = next;
            }
        })
        .then_some(h)
    }

    fn log(&self) {
        let mut bytes = [0; 4096];
        let mut b = Buffer::new(&mut bytes);
        unsafe {
            if self.name[0] != 0 {
                append!(b, c"  host '%s'", self.name.as_ptr());
            } else {
                append!(b, c"  host %#x", self.port);
            }
            append!(b, c" state %d", self.state);
            if self.tid != 0 {
                append!(b, c" tid=%llu", self.tid);
            }
            append!(b, c" at:");
            for (k, &pc) in self.pc[..self.len].iter().enumerate() {
                if b.remaining() <= 100 {
                    break;
                }
                if let Some(m) = module(pc) {
                    append!(b, c" %.32s+%#llx", m.name.as_ptr(), pc.wrapping_sub(m.base));
                    continue;
                }
                let info = lookup(pc, k);
                if info.has_symbol() {
                    if k == 0
                        && self.name[0] == 0
                        && CStr::from_ptr(info.symbol) == c"__workq_kernreturn"
                    {
                        return; // Idle, unnamed GCD pool worker.
                    }
                    append!(b, c" %.44s", info.symbol);
                } else if let Some(image) = info.image() {
                    append!(b, c" %.44s+%#lx", image, pc.wrapping_sub(info.base as u64));
                } else {
                    append!(b, c" %#llx", pc);
                }
            }
            dm_log(c"[dm] %s".as_ptr(), bytes.as_ptr());
        }
    }
}

struct HitchTiming {
    limit: u64,
    skip: u64,
}

unsafe extern "C" fn hitch_main(arg: Ptr) -> Ptr {
    unsafe {
        let timing = Box::from_raw(arg.cast::<HitchTiming>());
        pthread_setname_np(c"dm hitch dump".as_ptr());
        let mut guests = Vec::with_capacity(256);
        let mut hosts = Vec::with_capacity(64);
        let (mut seen, mut n) = (0, 0);
        while n < 24 {
            nanosleep(&[0, 2_000_000], null_mut());
            let p = dm_present_ns.load(SeqCst);
            let now = now_ns();
            if p == 0
                || p == seen
                || now.wrapping_sub(p) < timing.limit
                || now.wrapping_sub(g_t0_ns) < timing.skip
            {
                continue;
            }
            seen = p;
            n += 1;
            let mut ports = [0; 256];
            let mut count = 0;
            g_lock();
            let mut t = ALL;
            while !t.is_null() && count < ports.len() {
                if (*t).mport != 0 && (*t).exited == 0 {
                    ports[count] = (*t).mport;
                    count += 1;
                }
                t = (*t).all;
            }
            g_unlock();
            // Host suspensions must run outside G.
            hosts.clear();
            let me = mach_thread_self();
            other_ports(me, |port| {
                if hosts.len() < 64
                    && !ports[..count].contains(&port)
                    && let Some(h) = HostHitch::grab(port)
                {
                    hosts.push(h);
                }
            });
            mach_port_deallocate(mach_task_self_, me);
            guests.clear();
            g_lock();
            let mut t = ALL;
            while !t.is_null() && guests.len() < 256 {
                if (*t).started != 0 && (*t).exited == 0 {
                    guests.push(Hitch::grab(t));
                }
                t = (*t).all;
            }
            g_unlock();
            dm_log(
                c"[dm] hitch dump %d: no present for %.1f ms".as_ptr(),
                n,
                now.wrapping_sub(p) as f64 / 1e6,
            );
            for h in &hosts {
                h.log();
            }
            for h in &guests {
                h.log();
            }
        }
    }
    null_mut()
}

pub(super) unsafe fn hitch_init() {
    unsafe {
        let e = getenv(c"DM_HITCH_DUMP".as_ptr());
        if e.is_null() {
            return;
        }
        let ms = atoi(e);
        if ms <= 0 {
            return;
        }
        let skip = CStr::from_ptr(e)
            .to_bytes()
            .iter()
            .position(|&b| b == b':')
            .map_or(0, |i| {
                (atoi(e.add(i + 1)) as u64).wrapping_mul(1_000_000_000)
            });
        let timing = Box::into_raw(Box::new(HitchTiming {
            limit: ms as u64 * 1_000_000,
            skip,
        }));
        let mut tid = null_mut();
        if pthread_create(&mut tid, null(), hitch_main, timing.cast()) != 0 {
            drop(Box::from_raw(timing));
            return;
        }
        pthread_detach(tid);
        dm_log(c"[dm] DM_HITCH_DUMP=%s: host and guest threads are logged when no frame is presented for that many ms".as_ptr(),e);
    }
}

// Watchdog / crash diagnostics. G may be held by the faulting thread.
// Read the registry and gate frames through Mach so a concurrent unmap
// cannot turn a best-effort report into another fault.
fn word(addr: u64) -> Option<u32> {
    let mut value = 0u32;
    unsafe { read_at(addr, (&raw mut value) as usize, 4).then_some(value) }
}

fn raw_hex<const N: usize>(data: &[u64; N], out: &mut [c_char]) {
    let mut b = Buffer::new(out);
    for &v in data {
        unsafe {
            append!(b, c"%08x %08x ", v as u32, (v >> 32) as u32);
        }
    }
}

fn dump_guest_stack(t: &Thread, original: T) {
    let regs = t.svc_regs.load(SeqCst) as u64;
    let mut sr = [0u64; 100];
    if regs == 0 || t.wkind == 0 || !read_words(regs, &mut sr) {
        return;
    }
    let mut stack = [0u64; 160];
    let mut got = 0;
    let page = unsafe { vm_page_size };
    let size = size_of_val(&stack);
    // A shallow stack may have an inaccessible page immediately above it.
    while got < size {
        let addr = sr[99].wrapping_add(got as u64);
        let n = (size - got).min((page - (addr & (page - 1))) as usize);
        if !unsafe { read_at(addr, stack.as_mut_ptr() as usize + got, n) } {
            break;
        }
        got += n;
    }
    let mut current = [0u64];
    let reg_addr = (original as u64).wrapping_add(offset_of!(Thread, svc_regs) as u64);
    if got < 16 || !read_words(reg_addr, &mut current) || current[0] != regs {
        return;
    }
    let mut bytes = [0; 1100];
    let mut b = Buffer::new(&mut bytes);
    let mut frames = 0;
    unsafe {
        append!(b, c"[dm]   %#x guest stack:", t.handle);
        for (i, &pc) in stack[..got / 8].iter().enumerate() {
            if frames == 16 || b.remaining() <= 40 {
                break;
            }
            if let Some(m) = module(pc)
                && pc.wrapping_sub(m.base) < m.text_end
            {
                append!(
                    b,
                    c" [%d]%s+%#llx",
                    (i * 8) as i32,
                    m.name.as_ptr(),
                    pc.wrapping_sub(m.base)
                );
                frames += 1;
            }
        }
        append!(b, c" |");
        for (i, &v) in sr[19..=28].iter().enumerate() {
            append!(b, c" x%d=%#llx", 19 + i as i32, v);
        }
        fprintf(__stderrp, c"%s\n".as_ptr(), bytes.as_ptr());
    }
}

fn guest_trace(t: &Thread, me: u32) {
    if t.mport == 0 || t.exited != 0 || t.mport == me {
        return;
    }
    let mut regs = None;
    let mut raw = [[0u64; 16]; 2];
    let mut have_raw = [false; 2];
    let mut stack = [0u64; 128];
    let mut have_stack = false;
    let mut lrs = [0u64; 64];
    let mut len = 0;
    sample(t.mport, |s| {
        regs = Some((s.pc, s.x));
        if t.wkind == 0 {
            for i in 0..2 {
                let addr = s.x[19 + i];
                have_raw[i] = addr >= 1 << 32 && read_words(addr, &mut raw[i]);
            }
            have_stack = s.sp > 1 << 32 && read_words(s.sp, &mut stack);
        }
        let (mut fp, mut lr) = (s.fp, s.lr);
        while fp != 0 && len < lrs.len() {
            lrs[len] = lr;
            len += 1;
            let Some((next, ret)) = frame(fp) else { break };
            if next <= fp {
                break;
            }
            fp = next;
            lr = ret;
        }
    });
    let Some((pc, x)) = regs else { return };
    unsafe {
        if t.wkind == 0 {
            let mut bytes = [0; 400];
            let mut b = Buffer::new(&mut bytes);
            append!(b, c"[dm]   %#x registers pc=", t.handle);
            if let Some(m) = module(pc) {
                append!(b, c"%s+%#llx", m.name.as_ptr(), pc.wrapping_sub(m.base));
            } else {
                append!(b, c"%#llx", pc);
            }
            for (i, &v) in x[19..=28].iter().enumerate() {
                append!(b, c" x%d=%#llx", 19 + i as i32, v);
            }
            fprintf(__stderrp, c"%s\n".as_ptr(), bytes.as_ptr());
            for i in 0..2 {
                if !have_raw[i] {
                    continue;
                }
                let mut hex = [0; 420];
                raw_hex(&raw[i], &mut hex);
                let mut note = [0; 64];
                let vt = raw[i][0];
                if let Some(m) = module(vt) {
                    snprintf(
                        note.as_mut_ptr(),
                        note.len(),
                        c" (first 8 bytes = %s+%#llx)".as_ptr(),
                        m.name.as_ptr(),
                        vt.wrapping_sub(m.base),
                    );
                }
                fprintf(
                    __stderrp,
                    c"[dm]   %#x x%d → 128 bytes from %#llx%s: %s\n".as_ptr(),
                    t.handle,
                    19 + i as i32,
                    x[19 + i],
                    note.as_ptr(),
                    hex.as_ptr(),
                );
            }
        }
        if have_stack && module(pc).is_some() {
            for (r, row) in stack.as_chunks::<8>().0.iter().enumerate() {
                fprintf(__stderrp,c"[dm]   %#x stack sp+%#05x: %016llx %016llx %016llx %016llx %016llx %016llx %016llx %016llx\n".as_ptr(),
                    t.handle,(r*64) as u32,row[0],row[1],row[2],row[3],row[4],row[5],row[6],row[7]);
            }
        }
        let mut bytes = [0; 1024];
        let mut b = Buffer::new(&mut bytes);
        append!(b, c"[dm]   %#x backtrace:", t.handle);
        let mut frames = 0;
        for &lr in &lrs[..len] {
            if frames == 20 || b.remaining() <= 40 {
                break;
            }
            if let Some(m) = module(lr) {
                append!(b, c" %s+%#llx", m.name.as_ptr(), lr.wrapping_sub(m.base));
                frames += 1;
            }
        }
        fprintf(__stderrp, c"%s\n".as_ptr(), bytes.as_ptr());
    }
}

fn dump_guest(t: &mut Thread, original: T, me: u32) {
    let (image, offset) = location(t.last_lr.load(Relaxed));
    let mut name = [0; 32];
    let nm = unsafe { thr_name(t, name.as_mut_ptr(), name.len()) };
    let mut cpu = -1.0;
    if t.mport != 0
        && t.exited == 0
        && let Some(info) = basic_info(t.mport)
    {
        cpu = info.user_sec as f64
            + info.user_us as f64 / 1e6
            + info.system_sec as f64
            + info.system_us as f64 / 1e6;
    }
    let mut own = [0; 96];
    let mut life = [0; 96];
    let mut raw = [0u64; 8];
    let addr = t.waddr & !15;
    unsafe {
        if t.wkind == 1
            && t.waddr != 0
            && let Some(owner) = word(t.waddr)
        {
            snprintf(
                own.as_mut_ptr(),
                own.len(),
                c" owner %#x".as_ptr(),
                owner & !WAITERS_BIT,
            );
        } else if t.wkind == 2 && t.waddr != 0 {
            snprintf(
                own.as_mut_ptr(),
                own.len(),
                c" lock word %#x condvar key %#llx=%#x wait #%llu".as_ptr(),
                word(t.waddr).unwrap_or(0),
                t.wkey,
                word(t.wkey).unwrap_or(0),
                t.wseq,
            );
        }
        let have_raw = (1..=3).contains(&t.wkind) && t.waddr != 0 && read_words(addr, &mut raw);
        let now = now_ns();
        if t.exited != 0 {
            snprintf(
                life.as_mut_ptr(),
                life.len(),
                c" created at tick %u, exited at tick %u (%.1f s ago)".as_ptr(),
                t.born_tick,
                t.exit_tick,
                now.wrapping_sub(t.exit_ns) as f64 / 1e9,
            );
        } else if t.born_ns == 0 {
            snprintf(
                life.as_mut_ptr(),
                life.len(),
                c" present since process start".as_ptr(),
            );
        } else {
            snprintf(
                life.as_mut_ptr(),
                life.len(),
                c" created at tick %u (%.1f s ago)".as_ptr(),
                t.born_tick,
                now.wrapping_sub(t.born_ns) as f64 / 1e9,
            );
        }
        fprintf(__stderrp,c"[dm] thread %#x '%s' priority %d core %d mask %#llx CPU %.2fs svc %llu %s%s%s waits:%s addr=%#llx%s last svc %#x lr=%s+%#llx\n".as_ptr(),
            t.handle,nm,t.prio,t.core.load(Relaxed),t.mask.load(Relaxed),cpu,t.nsvc.load(Relaxed),
            if t.exited != 0 {c"exited"} else {c""}.as_ptr(), if t.started != 0 {c""} else {c"not started"}.as_ptr(),
            life.as_ptr(),wait_name(t.wkind,false),t.waddr,own.as_ptr(),t.last_svc.load(Relaxed),image,offset);
        if have_raw {
            let mut hex = [0; 200];
            raw_hex(&raw, &mut hex);
            fprintf(
                __stderrp,
                c"[dm]   %#x waited-for object, 64 bytes from %#llx: %s\n".as_ptr(),
                t.handle,
                addr,
                hex.as_ptr(),
            );
        }
    }
    dump_guest_stack(t, original);
    guest_trace(t, me);
}

fn dump_host(port: u32) {
    let mut pcs = [0; 12];
    let mut len = 0;
    sample(port, |s| {
        let (mut fp, mut pc) = (s.fp, s.pc);
        for slot in &mut pcs {
            *slot = pc;
            len += 1;
            let Some((next, ret)) = frame(fp) else { break };
            if next <= fp {
                break;
            }
            fp = next;
            pc = ret;
        }
    });
    if len == 0 {
        return;
    }
    let mut bytes = [0; 1200];
    let mut b = Buffer::new(&mut bytes);
    unsafe {
        append!(b, c"[dm] host thread %#x:", port);
        for (k, &pc) in pcs[..len].iter().enumerate() {
            if b.remaining() <= 80 {
                break;
            }
            if let Some(m) = module(pc) {
                append!(b, c" %s+%#llx", m.name.as_ptr(), pc.wrapping_sub(m.base));
                continue;
            }
            let info = lookup(pc, k);
            if info.has_symbol() {
                append!(
                    b,
                    c" %s+%#lx",
                    info.symbol,
                    pc.wrapping_sub(info.address as u64)
                );
            } else if let Some(image) = info.image() {
                append!(
                    b,
                    c" %s+%#lx(%#llx)",
                    image,
                    pc.wrapping_sub(info.base as u64),
                    pc
                );
            } else {
                append!(b, c" %#llx", pc);
            }
        }
        fprintf(__stderrp, c"%s\n".as_ptr(), bytes.as_ptr());
    }
}

fn handle_usage() -> usize {
    // Take small chunks because the crash handler may be on an alternate stack.
    let mut slots = [EMPTY; 64];
    let mut used = 0;
    unsafe {
        let table = (&raw const HANDLES).cast::<Slot>();
        for start in (1..MAX_H).step_by(slots.len()) {
            let n = (MAX_H - start).min(slots.len());
            if read_at(
                table.add(start) as u64,
                slots.as_mut_ptr() as usize,
                n * size_of::<Slot>(),
            ) {
                used += slots[..n].iter().filter(|s| s.kind != O_FREE).count();
            }
        }
    }
    used
}

#[unsafe(no_mangle)]
unsafe extern "C" fn svc_thread_dump() {
    unsafe {
        let mut next_id = [0x51u64];
        read_words((&raw const NEXT_ID) as u64, &mut next_id);
        fprintf(
            __stderrp,
            c"[dm] handle table use %d / %d, threads created so far %llu\n".as_ptr(),
            handle_usage() as i32,
            MAX_H as i32,
            next_id[0].wrapping_sub(0x51),
        );
        fprintf(
            __stderrp,
            c"[dm] same-core handoffs %llu, total %.1f ms, timed rechecks %llu\n".as_ptr(),
            PREEMPT_N.load(SeqCst),
            PREEMPT_NS.load(SeqCst) as f64 / 1e6,
            HAND_TIMEOUTS.load(Relaxed),
        );
        let mut head = [0u64];
        read_words((&raw const ALL) as u64, &mut head);
        let mut addr = head[0];
        let me = mach_thread_self();
        let mut ports = [0u32; MAX_H];
        let mut n = 0;
        // Bound the walk even if the fault has damaged a link. Thread holds
        // only integer, atomic and raw pointer fields, with no owned resources.
        while addr != 0 && n < ports.len() {
            let mut snapshot = std::mem::MaybeUninit::<Thread>::uninit();
            if !read_at(addr, snapshot.as_mut_ptr() as usize, size_of::<Thread>()) {
                break;
            }
            let t = snapshot.assume_init_mut();
            ports[n] = t.mport;
            n += 1;
            dump_guest(t, addr as T, me);
            if addr == t.all as u64 {
                break;
            }
            addr = t.all as u64;
        }
        other_ports(me, |port| {
            if !ports[..n].contains(&port) {
                dump_host(port);
            }
        });
        mach_port_deallocate(mach_task_self_, me);
    }
}
