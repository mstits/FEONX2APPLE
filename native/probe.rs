// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Optional, process-local macOS diagnostics. Port of dm/host/probe.c.
//! The host calls probe_install
//! before guest entry. Only the DM_CTL access tracer can add ranges later.
//! Keep the fault paths allocation-free and publish configuration before use.
use std::{
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::{
        Once, OnceLock,
        atomic::{
            AtomicBool, AtomicU32, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};

type Ptr = *mut c_void;
type Text = *const c_char;
const PAGE: usize = 0x4000;
const READ: i32 = 1;
const RW: i32 = 3;
const RX: i32 = 5;

// The loader maintains a stable array of module_t. Only read the fixed prefix.
#[repr(C)]
struct Module {
    name: [c_char; 16],
    _dir: MaybeUninit<usize>,
    base: u64,
    size: u64,
    _tail: MaybeUninit<[u8; 2576]>,
}

// arm64 Darwin stores FP, LR and SP immediately after X0..X28. The crash
// hooks receive the kernel ucontext_t in the native Darwin ABI.
#[repr(C)]
#[derive(Default)]
struct ThreadState {
    x: [u64; 32],
    pc: u64,
    _flags: u64,
}
#[repr(C)]
struct Machine {
    _exception: [u64; 2],
    ss: ThreadState,
    neon: [[u8; 16]; 32],
    _status: [u64; 2],
}
#[repr(C)]
struct Context {
    _prefix: [u64; 6],
    machine: *mut Machine,
}
#[repr(C)]
#[derive(Default)]
struct DlInfo {
    file: Text,
    base: Ptr,
    symbol: Text,
    address: Ptr,
}

const _: () = {
    assert!(
        size_of::<Module>() == 2616
            && offset_of!(Module, base) == 24
            && offset_of!(Module, size) == 32
    );
    assert!(offset_of!(Context, machine) == 48 && size_of::<Machine>() == 816);
    assert!(offset_of!(Machine, ss) == 16 && offset_of!(Machine, neon) == 288);
    assert!(size_of::<ThreadState>() == 272 && offset_of!(ThreadState, pc) == 256);
};

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    static mut g_t0_ns: u64;
    static __stderrp: Ptr;
    static mach_task_self_: u32;
    fn module_of(address: *const c_void) -> Ptr;
    fn dm_log(format: Text, ...);
    fn dm_guest_frame() -> u64;
    fn dm_backtrace(fp: u64);
    fn now_ns() -> u64;
    fn thr_cur_handle() -> u32;
    fn dm_guest_heap_range(base: *mut u64, length: *mut usize);
    fn svc_alias_range(base: *mut *mut u8, length: *mut usize);
    fn svc_thread_dump();
    fn crash_set_trap_hook(callback: unsafe extern "C" fn(Ptr) -> i32);
    fn dm_fault_hook_register(callback: unsafe extern "C" fn(Ptr, i32, Ptr) -> i32);
    fn getenv(name: Text) -> *mut c_char;
    fn strtoull(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn strtol(s: Text, end: *mut *mut c_char, base: i32) -> i64;
    fn flockfile(stream: Ptr);
    fn funlockfile(stream: Ptr);
    fn fprintf(stream: Ptr, format: Text, ...) -> i32;
    fn snprintf(buf: *mut c_char, len: usize, format: Text, ...) -> i32;
    fn fopen(path: Text, mode: Text) -> Ptr;
    fn fwrite(bytes: *const c_void, size: usize, count: usize, stream: Ptr) -> usize;
    fn fclose(stream: Ptr) -> i32;
    fn write(fd: i32, buf: *const c_void, len: usize) -> isize;
    fn dladdr(function: Ptr, info: *mut DlInfo) -> i32;
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn getpagesize() -> i32;
    fn mprotect(base: Ptr, len: usize, prot: i32) -> i32;
    fn sys_icache_invalidate(base: Ptr, len: usize);
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
    fn mach_vm_region(
        task: u32,
        at: *mut u64,
        size: *mut u64,
        flavor: i32,
        info: *mut i32,
        count: *mut u32,
        object: *mut u32,
    ) -> i32;
    fn mach_vm_remap(
        task: u32,
        target: *mut u64,
        size: u64,
        mask: u64,
        flags: i32,
        source: u32,
        at: u64,
        copy: i32,
        current: *mut i32,
        max: *mut i32,
        inherit: u32,
    ) -> i32;
    fn pthread_create(
        thread: *mut Ptr,
        attr: *const c_void,
        start: unsafe extern "C" fn(Ptr) -> Ptr,
        arg: Ptr,
    ) -> i32;
    fn pthread_detach(thread: Ptr) -> i32;
    fn usleep(microseconds: u32) -> i32;
    fn mach_thread_self() -> u32;
    fn task_threads(task: u32, threads: *mut *mut u32, count: *mut u32) -> i32;
    fn thread_suspend(thread: u32) -> i32;
    fn thread_resume(thread: u32) -> i32;
    fn thread_get_state(thread: u32, flavor: i32, state: *mut u32, count: *mut u32) -> i32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
    fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
}

macro_rules! log {
    ($format:expr $(, $arg:expr)* $(,)?) => {{
        unsafe { dm_log($format.as_ptr() $(, $arg)*) }
    }};
}
macro_rules! fatal {
    ($format:expr $(, $arg:expr)* $(,)?) => {{
        log!($format $(, $arg)*);
        std::process::abort()
    }};
}
macro_rules! out {
    ($format:expr $(, $arg:expr)* $(,)?) => {{
        unsafe { fprintf(__stderrp, $format.as_ptr() $(, $arg)*); }
    }};
}
fn report(f: impl FnOnce()) {
    unsafe { flockfile(__stderrp) };
    f();
    unsafe { funlockfile(__stderrp) };
}

fn elapsed() -> f64 {
    unsafe { now_ns().wrapping_sub(g_t0_ns) as f64 / 1e9 }
}
fn env(key: &CStr) -> Option<&'static CStr> {
    // The host sets these environment strings before installing the hooks.
    let p = unsafe { getenv(key.as_ptr()) };
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) })
}
fn tail(s: &CStr, n: usize) -> &CStr {
    &s[n.min(s.count_bytes())..]
}
fn find(s: &CStr, c: u8) -> Option<&CStr> {
    s.to_bytes()
        .iter()
        .position(|&v| v == c)
        .map(|i| tail(s, i + 1))
}
fn number(s: &CStr, base: i32) -> (u64, &CStr) {
    let mut end = ptr::null_mut();
    // strtoull returns the end within the same terminated input.
    unsafe {
        let n = strtoull(s.as_ptr(), &mut end, base);
        (n, CStr::from_ptr(end))
    }
}
fn signed(s: &CStr, base: i32) -> (i64, &CStr) {
    let mut end = ptr::null_mut();
    unsafe {
        let n = strtol(s.as_ptr(), &mut end, base);
        (n, CStr::from_ptr(end))
    }
}
fn fields<'a>(spec: &CStr, buf: &'a mut [u8; 512], delim: u8) -> impl Iterator<Item = &'a CStr> {
    let n = spec.count_bytes().min(buf.len() - 1);
    for (dest, &b) in buf.iter_mut().zip(spec.to_bytes()).take(n) {
        *dest = if b == delim { 0 } else { b };
    }
    buf[n] = 0;
    buf[..=n]
        .split_inclusive(|&b| b == 0)
        .filter(|s| s.len() > 1)
        .filter_map(|s| CStr::from_bytes_with_nul(s).ok())
}

#[derive(Copy, Clone)]
struct Image {
    name: &'static CStr,
    base: u64,
    size: u64,
}
unsafe fn image(m: *const Module) -> Image {
    // The loader has already published the immutable module prefix.
    unsafe {
        Image {
            name: CStr::from_ptr((*m).name.as_ptr()),
            base: (*m).base,
            size: (*m).size,
        }
    }
}
fn lookup(name: &[u8]) -> Option<Image> {
    unsafe {
        (0..g_nmod)
            .rev()
            .map(|i| image(g_mod.add(i as usize)))
            .find(|m| m.name.to_bytes() == name)
    }
}
fn containing(addr: u64) -> Option<Image> {
    let m = unsafe { module_of(addr as *const c_void) };
    (!m.is_null()).then(|| unsafe { image(m.cast()) })
}
fn symbol(addr: u64) -> Option<(Text, u64)> {
    let mut d = DlInfo::default();
    (unsafe { dladdr(addr as Ptr, &mut d) } != 0 && !d.symbol.is_null())
        .then_some((d.symbol, addr.wrapping_sub(d.address as u64)))
}
fn location(tag: &CStr, addr: u64) {
    let pair = containing(addr)
        .map(|m| (m.name.as_ptr(), addr.wrapping_sub(m.base)))
        .or_else(|| symbol(addr));
    match pair {
        Some((name, off)) => out!(c" %s=%s+%#llx", tag.as_ptr(), name, off),
        None => out!(c" %s=%#llx", tag.as_ptr(), addr),
    }
}

// Mach copies may fail for an uncommitted guest page. Never turn a guest
// pointer from a register or a heap list into a Rust reference.
fn read(addr: u64, bytes: &mut [u8]) -> Option<usize> {
    let mut got = 0;
    let err = unsafe {
        vm_read_overwrite(
            mach_task_self_,
            addr as usize,
            bytes.len(),
            bytes.as_mut_ptr().addr(),
            &mut got,
        )
    };
    (err == 0 && got <= bytes.len()).then_some(got)
}
fn load<const N: usize>(addr: u64) -> Option<[u8; N]> {
    let mut b = [0; N];
    (read(addr, &mut b) == Some(N)).then_some(b)
}
fn word(addr: u64) -> Option<u64> {
    load(addr).map(u64::from_le_bytes)
}
fn field(addr: u64, off: u64) -> u64 {
    word(addr.wrapping_add(off)).unwrap_or_default()
}
fn printable(b: u8) -> bool {
    (32..=126).contains(&b)
}
fn print_string(addr: u64) {
    let mut buf = [0u8; 80];
    if addr < 0x1000 {
        return;
    }
    let Some(got) = read(addr, &mut buf[..79]) else {
        return;
    };
    let n = buf[..got].iter().take_while(|&&v| printable(v)).count();
    if n >= 3 && buf[n] == 0 {
        out!(c" \"%.*s\"", n as i32, buf.as_ptr());
    } else if got >= 24 {
        // String object with {pointer, length, capacity}.
        let mut data = [0u8; 96];
        let p = u64::from_le_bytes(buf[..8].try_into().unwrap());
        let n = usize::from_le_bytes(buf[8..16].try_into().unwrap());
        if (3..data.len()).contains(&n)
            && read(p, &mut data[..n]) == Some(n)
            && data[..n].iter().copied().all(printable)
        {
            out!(c" S\"%.*s\"", n as i32, data.as_ptr());
        }
    }
}

struct Heap {
    layout: [u64; 5],
    frame: i64,
    want: Option<&'static CStr>,
    words: bool,
    raw: bool,
}
impl Heap {
    fn configure() -> Self {
        let mut layout = [0, 0x28, 0x30, 0xb0, 0xc8];
        if let Some(mut s) = env(c"DM_PROBE_HEAP") {
            for off in &mut layout {
                let (num, rest) = number(s, 16);
                if rest == s {
                    break;
                }
                *off = num;
                if !rest.to_bytes().starts_with(b",") {
                    break;
                }
                s = tail(rest, 1);
            }
        }
        Self {
            layout,
            frame: env(c"DM_PROBE_HEAPFRAME").map_or(-1, |s| signed(s, 16).0),
            want: env(c"DM_PROBE_HEAPNAME"),
            words: env(c"DM_PROBE_HEAPWORDS").is_some(),
            raw: env(c"DM_PROBE_HEAPRAW").is_some(),
        }
    }
    fn name(&self, h: u64) -> [u8; 128] {
        let mut buf = [0; 128];
        if self.layout[0] != 0 {
            let ptr = field(h, self.layout[0]);
            if ptr != 0 {
                let n = read(ptr, &mut buf[..127]).unwrap_or_default();
                let end = buf[..n].iter().take_while(|&&v| printable(v)).count();
                buf[end] = 0;
            }
        }
        buf
    }
    fn matches(&self, h: u64) -> bool {
        let Some(want) = self.want else { return true };
        let name = self.name(h);
        let bytes = CStr::from_bytes_until_nul(&name).unwrap().to_bytes();
        want.is_empty()
            || bytes
                .windows(want.count_bytes())
                .any(|w| w == want.to_bytes())
    }
    fn walk(&self, h: u64) {
        let name = self.name(h);
        let start = field(h, self.layout[1]);
        let size = field(h, self.layout[2]);
        let vt = field(h, 0);
        if self.frame > 0
            && vt != 0
            && containing(vt)
                .is_some_and(|m| m.name == c"main" && vt.wrapping_sub(m.base) == self.frame as u64)
        {
            let head = field(h, 0xe0);
            let tail = field(h, 0xe8);
            out!(
                c"[dm]   FrameHeap %#llx \"%s\" size %#llx head +%#llx tail +%#llx free %#llx\n",
                h,
                name.as_ptr(),
                size,
                head.wrapping_sub(start),
                tail.wrapping_sub(start),
                tail.wrapping_sub(head)
            );
            return;
        }
        out!(
            c"[dm]   ExpHeap %#llx \"%s\" start %#llx size %#llx\n",
            h,
            name.as_ptr(),
            start,
            size
        );
        if self.raw {
            out!(c"[dm]   heap words:");
            for k in (0..0x130u32).step_by(8) {
                out!(c"%s+%x=", indent(k % 64 == 0), k);
                show_word(field(h, k as u64));
            }
            out!(c"\n");
        }
        for (i, label) in [c"free", c"used"].into_iter().enumerate() {
            let list = h.wrapping_add(self.layout[3 + i]);
            let offset = field(list, 0x14) as i32 as i64;
            let mut node = field(list, 8);
            let (mut n, mut sum, mut pads) = (0u32, 0u64, 0u64);
            out!(c"[dm]   %s:", label.as_ptr());
            while node != 0 && node != list && n < 4000 {
                let block = node.wrapping_sub_signed(offset);
                let pos = block.wrapping_sub(start);
                let size = field(block, 0x18);
                let pad = (field(block, 0x10) >> 16) as u16 as u32;
                if self.words && i == 1 {
                    out!(c"\n[dm]     %llx+%llx pad %x: ", pos, size, pad);
                    show_word(field(block, 0x20));
                    out!(c" ");
                    show_word(field(block, 0x28));
                } else {
                    out!(c"%s%llx+%llx", indent(n.is_multiple_of(8)), pos, size);
                    if pad != 0 {
                        out!(c"p%x", pad)
                    }
                }
                sum = sum.wrapping_add(size);
                pads += u64::from(pad);
                n += 1;
                node = field(node, 8);
            }
            out!(
                c"\n[dm]   %s %d blocks %#llx bytes, alignment pads %#llx\n",
                label.as_ptr(),
                n,
                sum,
                pads
            );
        }
    }
}
fn indent(newline: bool) -> Text {
    if newline { c"\n[dm]     " } else { c" " }.as_ptr()
}
fn show_word(v: u64) {
    if v > 0x10000
        && let Some(m) = containing(v)
    {
        out!(c"%s+%llx", m.name.as_ptr(), v.wrapping_sub(m.base));
    } else {
        out!(c"%llx", v)
    }
}

fn dump_once() {
    static DONE: AtomicBool = AtomicBool::new(false);
    let Some(spec) = env(c"DM_PROBE_DUMP") else {
        return;
    };
    if DONE.swap(true, Relaxed) {
        return;
    }
    let mut buf = [0; 512];
    let mut input = fields(spec, &mut buf, b':');
    let (Some(m), Some(off), Some(len)) = (
        input.next().and_then(|s| lookup(s.to_bytes())),
        input.next(),
        input.next(),
    ) else {
        log!(c"[dm] DM_PROBE_DUMP format: module:offset:length[:file]");
        return;
    };
    let mut default = [0; 512];
    let file = if let Some(s) = input.next() {
        s.as_ptr()
    } else {
        let (root, suffix) = match env(c"DM_ROOT") {
            Some(root) => (root, c""),
            None => (env(c"HOME").unwrap_or(c"(null)"), c"/dm-work"),
        };
        unsafe {
            snprintf(
                default.as_mut_ptr(),
                default.len(),
                c"%s%s/run/platform/probe_dump.bin".as_ptr(),
                root.as_ptr(),
                suffix.as_ptr(),
            );
        }
        default.as_ptr()
    };
    let stream = unsafe { fopen(file, c"wb".as_ptr()) };
    if stream.is_null() {
        return;
    }
    // Copy a bounded chunk at a time: an invalid range in DM_PROBE_DUMP
    // must not create an invalid slice or cause a second fault.
    let mut p = m.base.wrapping_add(number(off, 16).0);
    let mut left = number(len, 16).0;
    let mut data = [0u8; 1024];
    while left != 0 {
        let n = data.len().min(left as usize);
        if read(p, &mut data[..n]) != Some(n)
            || unsafe { fwrite(data.as_ptr().cast(), 1, n, stream) } != n
        {
            break;
        }
        p = p.wrapping_add(n as u64);
        left -= n as u64;
    }
    unsafe { fclose(stream) };
    log!(
        c"[dm] probe dump %s+%s length %s → %s",
        m.name.as_ptr(),
        off.as_ptr(),
        len.as_ptr(),
        file
    );
}

struct Filter {
    reg: usize,
    offset: Option<u64>,
    value: u64,
}
impl Filter {
    fn parse(mut s: &CStr) -> Self {
        let indirect = s.to_bytes().starts_with(b"[");
        if indirect {
            s = tail(s, 1)
        }
        if !s.to_bytes().starts_with(b"x") {
            fatal!(c"[dm] FATAL DM_PROBE filter format: ?xN=value or ?[xN+offset]=value")
        }
        let (reg, mut rest) = signed(tail(s, 1), 10);
        let mut offset = None;
        if indirect {
            let mut off = 0;
            if rest.to_bytes().starts_with(b"+") {
                (off, rest) = signed(tail(rest, 1), 16)
            }
            if rest.to_bytes().starts_with(b"]") {
                rest = tail(rest, 1)
            }
            offset = u64::try_from(off).ok();
        }
        if !rest.to_bytes().starts_with(b"=") {
            fatal!(c"[dm] FATAL DM_PROBE filter missing =")
        }
        Self {
            reg: reg as usize & 31,
            offset,
            value: number(tail(rest, 1), 16).0,
        }
    }
    fn matches(&self, ss: &ThreadState) -> bool {
        let x = ss.x[self.reg];
        self.offset.map_or(Some(x), |off| word(x.wrapping_add(off))) == Some(self.value)
    }
}
struct Dump {
    reg: usize,
    off: u64,
    indirect: bool,
    post: u64,
}
impl Dump {
    fn parse(mut s: &CStr) -> Self {
        let indirect = s.to_bytes().starts_with(b"*");
        if indirect {
            s = tail(s, 1)
        }
        let mut reg = 0;
        if s.to_bytes().starts_with(b"x") {
            (reg, s) = signed(tail(s, 1), 10);
            if s.to_bytes().starts_with(b"+") {
                s = tail(s, 1)
            }
        }
        let (off, rest) = signed(s, 16);
        let post = if indirect && rest.to_bytes().starts_with(b"+") {
            signed(tail(rest, 1), 16).0 as u64
        } else {
            0
        };
        Self {
            reg: reg as usize & 31,
            off: off as u64 & 0xffffff,
            indirect,
            post,
        }
    }
    fn print(&self, ss: &ThreadState) {
        let mut p = ss.x[self.reg].wrapping_add(self.off);
        if self.indirect {
            let Some(ptr) = word(p).filter(|p| *p != 0) else {
                return;
            };
            p = ptr.wrapping_add(self.post);
        }
        if p != 0
            && let Some(bytes) = load::<16>(p)
        {
            out!(
                c" [%sx%d+%#lx]",
                if self.indirect { c"*" } else { c"" }.as_ptr(),
                self.reg as i32,
                self.off
            );
            if self.post != 0 {
                out!(c"+%#lx", self.post)
            }
            out!(c"=");
            for b in bytes {
                out!(c"%02x", u32::from(b))
            }
        }
    }
}

struct Probe {
    at: u64,
    slot: u64,
    name: [c_char; 40],
    dump: Option<Dump>,
    filter: Option<Filter>,
    heap_reg: Option<usize>,
    hits: AtomicU32,
    seen: AtomicU32,
}
struct Probes {
    entries: Vec<Probe>,
    first: u64,
    last: u64,
    every: u32,
    limit: u32,
    heap: Heap,
}
static PROBES: OnceLock<Probes> = OnceLock::new();
impl Probe {
    fn install(s: &CStr, slot: *mut u32) -> Self {
        let Some(suffix) = find(s, b':') else {
            fatal!(c"[dm] FATAL DM_PROBE format: module:offset")
        };
        let name = &s.to_bytes()[..s.count_bytes() - suffix.count_bytes() - 1];
        let Some(m) = lookup(name) else {
            fatal!(
                c"[dm] FATAL DM_PROBE: no such module %.*s",
                name.len() as i32,
                name.as_ptr()
            )
        };
        let off = number(suffix, 16).0;
        let Some(at) = m
            .base
            .checked_add(off)
            .filter(|at| at.is_multiple_of(4) && m.size.checked_sub(off).is_some_and(|n| n >= 4))
        else {
            fatal!(c"[dm] FATAL DM_PROBE: invalid instruction offset")
        };
        // The user must select a non-PC-relative instruction
        // where x16 is dead. The slot returns via ldr x16, #8 / br x16.
        let site = at as *mut u32;
        let page = (at & !(PAGE as u64 - 1)) as Ptr;
        let mut label = [0; 40];
        unsafe {
            let op = site.read();
            slot.write(op);
            slot.add(1).write(0x5800_0050);
            slot.add(2).write(0xd61f_0200);
            slot.add(3)
                .cast::<u64>()
                .write_unaligned(at.wrapping_add(4));
            if mprotect(page, PAGE, RW) != 0 {
                dm_log(c"[dm] FATAL probe mprotect".as_ptr());
                std::process::abort()
            }
            site.write(0xd43e_0000);
            mprotect(page, PAGE, RX);
            sys_icache_invalidate(site.cast(), 4);
            snprintf(
                label.as_mut_ptr(),
                label.len(),
                c"%s+%#llx".as_ptr(),
                m.name.as_ptr(),
                off,
            );
            dm_log(
                c"[dm] probe %s (original instruction %08x)".as_ptr(),
                label.as_ptr(),
                op,
            );
        }
        Self {
            at,
            slot: slot as u64,
            name: label,
            dump: find(suffix, b'@').map(Dump::parse),
            heap_reg: find(suffix, b'!')
                .filter(|s| s.to_bytes().starts_with(b"x"))
                .map(|s| signed(tail(s, 1), 10).0 as usize & 31),
            filter: find(suffix, b'?').map(Filter::parse),
            hits: AtomicU32::new(0),
            seen: AtomicU32::new(0),
        }
    }
    fn hit(&self, p: &Probes, ss: &ThreadState) {
        let frame = unsafe { dm_guest_frame() };
        if frame < p.first || frame > p.last {
            return;
        }
        let seen = if p.every != 0 {
            let n = self.seen.fetch_add(1, Relaxed).wrapping_add(1);
            if !n.is_multiple_of(p.every) {
                return;
            }
            Some(n)
        } else {
            None
        };
        if (p.limit != 0 && self.hits.load(Relaxed) >= p.limit)
            || self.filter.as_ref().is_some_and(|f| !f.matches(ss))
            || self.heap_reg.is_some_and(|r| !p.heap.matches(ss.x[r]))
        {
            return;
        }
        dump_once();
        report(|| {
            let hit = self.hits.fetch_add(1, Relaxed).wrapping_add(1);
            out!(
                c"[dm] PROBE %s #%u [%.4fs] F=%llu T=%x",
                self.name.as_ptr(),
                seen.unwrap_or(hit),
                elapsed(),
                frame,
                thr_cur_handle()
            );
            for (r, &value) in ss.x[..8].iter().enumerate() {
                out!(c" x%d=%#llx", r as i32, value);
                print_string(value);
            }
            for (r, &value) in ss.x[..24].iter().enumerate().skip(19) {
                out!(c" x%d=%#llx", r as i32, value)
            }
            if env(c"DM_PROBE_ALL").is_some() {
                for (r, &value) in ss.x[..19].iter().enumerate().skip(8) {
                    out!(c" x%d=%#llx", r as i32, value)
                }
            }
            out!(c" lr=%#llx x8=%#llx", ss.x[30], ss.x[8]);
            if let Some((name, off)) = symbol(ss.x[8]) {
                out!(c" (%s+%#lx)", name, off)
            }
            if let Some(d) = &self.dump {
                d.print(ss)
            }
            out!(c"\n");
            if let Some(r) = self.heap_reg {
                p.heap.walk(ss.x[r])
            }
            unsafe { dm_backtrace(ss.x[29]) };
        });
    }
}
unsafe extern "C" fn probe_hit(uc: Ptr) -> i32 {
    let Some(p) = PROBES.get() else { return 0 };
    // The OS lends this thread's signal context to the hook for this call.
    let ss = unsafe { &mut (*(*uc.cast::<Context>()).machine).ss };
    let Some(entry) = p.entries.iter().find(|e| e.at == ss.pc) else {
        return 0;
    };
    entry.hit(p, ss);
    ss.pc = entry.slot;
    1
}

#[unsafe(no_mangle)]
extern "C" fn probe_install() {
    unsafe { crash_set_trap_hook(probe_hit) };
    PROBES.get_or_init(|| {
        let (first, last) = env(c"DM_PROBE_FRAMES").map_or((0, u64::MAX), |s| {
            let (first, rest) = number(s, 10);
            let last = if rest.to_bytes().starts_with(b"-") {
                number(tail(rest, 1), 10).0
            } else {
                first
            };
            (first, last)
        });
        let mut entries = Vec::new();
        if let Some(spec) = env(c"DM_PROBE") {
            let mut buf = [0; 512];
            let mut slots = ptr::null_mut::<u32>();
            for s in fields(spec, &mut buf, b',') {
                if entries.len() == 16 {
                    fatal!(c"[dm] FATAL too many probes")
                }
                if slots.is_null() {
                    slots = unsafe { mmap(ptr::null_mut(), PAGE, RW, 0x1002, -1, 0) }.cast();
                    if slots.is_null() || slots.addr() == usize::MAX {
                        fatal!(c"[dm] FATAL probe mmap")
                    }
                }
                entries.push(Probe::install(s, unsafe { slots.add(entries.len() * 8) }));
            }
            if !slots.is_null() {
                unsafe {
                    mprotect(slots.cast(), PAGE, RX);
                    sys_icache_invalidate(slots.cast(), PAGE);
                }
            }
        }
        Probes {
            entries,
            first,
            last,
            heap: Heap::configure(),
            limit: env(c"DM_PROBE_LIMIT").map_or(0, |s| number(s, 10).0 as u32),
            every: env(c"DM_PROBE_EVERY").map_or(0, |s| number(s, 10).0 as u32),
        }
    });
    watch_install();
}

struct Store {
    addr: u64,
    len: usize,
    data: [u8; 64],
    write_back: Option<(usize, u64)>,
}
impl Machine {
    fn data(&self, r: usize) -> u64 {
        if r == 31 { 0 } else { self.ss.x[r] }
    }
    fn copy_reg(&self, r: usize, vector: bool, output: &mut [u8]) {
        if vector {
            output.copy_from_slice(&self.neon[r][..output.len()])
        } else {
            output.copy_from_slice(&self.data(r).to_le_bytes()[..output.len()])
        }
    }
    // Decode only store forms whose complete effect can be represented as
    // bytes plus optional base-register writeback. Atomics run on the CPU.
    fn decode(&self, op: u32) -> Option<Store> {
        let rt = (op & 31) as usize;
        let rn = ((op >> 5) & 31) as usize;
        let vector = op & (1 << 26) != 0;
        let base = self.ss.x[rn];
        let mut store = Store {
            addr: base,
            len: 0,
            data: [0; 64],
            write_back: None,
        };
        if op & 0xffff_ffe0 == 0xd50b_7420 {
            // DC ZVA
            store.addr = self.data(rt) & !63;
            store.len = 64;
            return Some(store);
        }
        let size = op >> 30;
        if op & 0x3a00_0000 == 0x2800_0000 {
            // STP, STNP
            if op & (1 << 22) != 0 || size == 3 || (!vector && size == 1) {
                return None;
            }
            let width = if vector {
                4 << size
            } else if size == 2 {
                8
            } else {
                4
            };
            let imm = ((op << 10) as i32 >> 25) as i64 * width as i64;
            store.index(rn, (op >> 23) & 3, imm);
            store.len = 2 * width;
            self.copy_reg(rt, vector, &mut store.data[..width]);
            self.copy_reg(
                ((op >> 10) & 31) as usize,
                vector,
                &mut store.data[width..store.len],
            );
            return Some(store);
        }
        let width = match (vector, (op >> 22) & 3, size) {
            (_, 0, _) => 1 << size,
            (true, 2, 0) => 16,
            _ => return None,
        };
        if op & 0x3b00_0000 == 0x3900_0000 {
            // STR unsigned
            store.addr = base.wrapping_add(u64::from((op >> 10) & 4095) * width as u64);
        } else if op & 0x3b20_0000 == 0x3800_0000 {
            // STUR, pre/post-index STR
            let mode = (op >> 10) & 3;
            if mode == 2 {
                return None;
            }
            store.index(rn, mode, ((op << 11) as i32 >> 23) as i64);
        } else if op & 0x3b20_0c00 == 0x3820_0800 {
            // register offset
            let x = self.data(((op >> 16) & 31) as usize);
            let off = match (op >> 13) & 7 {
                2 => x as u32 as u64,
                6 => x as i32 as i64 as u64,
                3 | 7 => x,
                _ => return None,
            };
            let scale = if op & (1 << 12) != 0 { width as u64 } else { 1 };
            store.addr = base.wrapping_add(off.wrapping_mul(scale));
        } else {
            return None;
        }
        store.len = width;
        self.copy_reg(rt, vector, &mut store.data[..width]);
        Some(store)
    }
}
impl Store {
    fn index(&mut self, rn: usize, mode: u32, imm: i64) {
        let next = self.addr.wrapping_add_signed(imm);
        if mode != 1 {
            self.addr = next
        }
        if mode == 1 || mode == 3 {
            self.write_back = Some((rn, next))
        }
    }
}

struct Watch {
    addr: AtomicU64,
    len: u64,
    page_size: u64,
    relative: Option<u64>,
    alias: AtomicU64,
    armed: AtomicBool,
    seen: [AtomicU64; 16],
}
static WATCH: OnceLock<Watch> = OnceLock::new();

fn read_value(addr: u64, n: u64) -> Option<u64> {
    let mut bytes = [0; 8];
    let n = n.min(8) as usize;
    (read(addr, &mut bytes[..n]) == Some(n)).then(|| u64::from_le_bytes(bytes))
}
fn finish_watch(ss: &ThreadState, pc: u64) {
    location(c"pc", pc);
    location(c"lr", ss.x[30]);
    out!(c"\n");
    unsafe { dm_backtrace(ss.x[29]) };
}
impl Watch {
    fn page(&self, at: u64) -> u64 {
        at & !(self.page_size - 1)
    }
    fn handle(&self, at: u64, mc: &mut Machine) {
        let page = self.page(at);
        let pc = mc.ss.pc;
        // The synchronous data abort points to the instruction being executed.
        let op = unsafe { (pc as *const u32).read_unaligned() };
        let alias = self.alias.load(Acquire);
        let overlaps = |p: u64, n: u64| p < at.wrapping_add(self.len) && p.wrapping_add(n) > at;
        let value = || read_value(at, self.len).unwrap_or_default();
        if alias != 0
            && let Some(store) = mc.decode(op)
        {
            let hit = overlaps(store.addr, store.len as u64);
            let old = if hit { value() } else { 0 };
            for (i, &b) in store.data[..store.len].iter().enumerate() {
                let addr = store.addr.wrapping_add(i as u64);
                let dest = if self.page(addr) == page {
                    alias.wrapping_add(addr - page)
                } else {
                    addr
                };
                // Only the watched page is protected. A store may span its
                // boundary, in which case the remaining bytes use the real VA.
                unsafe { (dest as *mut u8).write_volatile(b) };
            }
            if let Some((reg, v)) = store.write_back {
                mc.ss.x[reg] = v
            }
            mc.ss.pc = pc.wrapping_add(4);
            if hit {
                report(|| {
                    out!(
                        c"[dm] WATCH %#llx [%.4fs] T=%x store of %u bytes at %#llx: %#llx → %#llx",
                        at,
                        elapsed(),
                        thr_cur_handle(),
                        store.len as u32,
                        store.addr,
                        old,
                        value()
                    );
                    finish_watch(&mc.ss, pc);
                });
            }
            return;
        }
        let exclusive = op & 0x3f00_0000 == 0x0800_0000;
        if exclusive || op & 0x3f20_0c00 == 0x3820_0000 {
            let base = mc.ss.x[((op >> 5) & 31) as usize];
            let mut len = 1u32 << (op >> 30);
            if op & 0xbfa0_0000 == 0x8820_0000 {
                len *= 2
            }
            if overlaps(base, len as u64) {
                report(|| {
                    out!(c"[dm] WATCH %#llx [%.4fs] T=%x %s store of %u bytes at %#llx (instruction %08x, not emulated), value before %#llx",at,elapsed(),thr_cur_handle(),if exclusive {c"exclusive"} else {c"atomic"}.as_ptr(),len,base,op,value());
                    finish_watch(&mc.ss, pc);
                });
            }
        }
        // Unknown stores retry on the original page. The arm thread restores
        // protection on its next tick. Log each unhandled PC only once.
        for entry in &self.seen {
            match entry.compare_exchange(0, pc, Relaxed, Relaxed) {
                Err(v) if v == pc => break,
                Err(_) => continue,
                Ok(_) => {
                    report(|| {
                        out!(
                            c"[dm] WATCH: instruction %08x not emulated, page unprotected for it:",
                            op
                        );
                        location(c"pc", pc);
                        out!(c"\n");
                    });
                    break;
                }
            }
        }
        unsafe { mprotect(page as Ptr, self.page_size as usize, RW) };
        self.armed.store(false, Release);
    }

    fn arm(&self, at: u64) {
        let page = self.page(at);
        let task = unsafe { mach_task_self_ };
        let mut start = page;
        let (mut size, mut object) = (0, 0);
        let mut info = [0i32; 9]; // VM_REGION_BASIC_INFO_64
        let mut count = info.len() as u32;
        let rc = unsafe {
            mach_vm_region(
                task,
                &mut start,
                &mut size,
                9,
                info.as_mut_ptr(),
                &mut count,
                &mut object,
            )
        };
        if rc != 0 {
            return;
        }
        if object != 0 {
            unsafe { mach_port_deallocate(task, object) };
        }
        if start > page || info[0] & 2 == 0 {
            return;
        }
        if self.alias.load(Acquire) == 0 {
            let (mut address, mut current, mut max) = (0, 0, 0);
            // One shared, writable alias within this task. Keep it for the
            // watch's lifetime, including periods when the page is unarmed.
            let ok = unsafe {
                mach_vm_remap(
                    task,
                    &mut address,
                    self.page_size,
                    0,
                    1,
                    task,
                    page,
                    0,
                    &mut current,
                    &mut max,
                    2,
                )
            } == 0
                && address != 0;
            if ok {
                self.alias.store(address, Release)
            }
            let suffix = if ok {
                c""
            } else {
                c" ([RED] no alias mapping: every store unprotects the page)"
            };
            log!(
                c"[dm] WATCH %#llx armed, value %#llx%s",
                at,
                read_value(at, self.len).unwrap_or_default(),
                suffix.as_ptr()
            );
        }
        self.armed.store(true, Release);
        if unsafe { mprotect(page as Ptr, self.page_size as usize, READ) } != 0 {
            self.armed.store(false, Release);
        }
    }
}
unsafe extern "C" fn watch_fault(addr: Ptr, write: i32, uc: Ptr) -> i32 {
    let Some(w) = WATCH.get() else { return 0 };
    let at = w.addr.load(Acquire);
    if write == 0 || at == 0 || w.page(addr as u64) != w.page(at) {
        return 0;
    }
    w.handle(at, unsafe { &mut *(*uc.cast::<Context>()).machine });
    1
}
fn tick() {
    unsafe { usleep(1000) };
}
fn heap_base() -> u64 {
    loop {
        let mut base = 0;
        unsafe { dm_guest_heap_range(&mut base, ptr::null_mut()) };
        if base != 0 {
            return base;
        }
        tick()
    }
}
unsafe extern "C" fn watch_arm(_: Ptr) -> Ptr {
    let Some(w) = WATCH.get() else {
        return ptr::null_mut();
    };
    let at = if let Some(offset) = w.relative {
        let base = heap_base();
        let at = base.wrapping_add(offset);
        w.addr.store(at, Release);
        log!(
            c"[dm] write watch on heap %#llx + %#llx = %#llx",
            base,
            offset,
            at
        );
        at
    } else {
        w.addr.load(Acquire)
    };
    loop {
        if at != 0 && !w.armed.load(Acquire) {
            w.arm(at)
        }
        tick()
    }
}

struct Poll {
    heap: bool,
    alias: bool,
    addr: u64,
    len: u64,
    want: Option<u64>,
}
static POLL: OnceLock<Poll> = OnceLock::new();

fn snapshot() {
    const MAX: usize = 256;
    let mut frames = [[0u64; 10]; MAX];
    let mut keep = [0u32; MAX];
    let mut threads = ptr::null_mut();
    let (mut total, mut n) = (0, 0);
    // No locks, output or allocations until all successfully suspended
    // threads have resumed. Release every returned send right, even for
    // threads skipped because the snapshot buffer filled.
    unsafe {
        let task = mach_task_self_;
        let current = mach_thread_self();
        if task_threads(task, &mut threads, &mut total) != 0 {
            mach_port_deallocate(task, current);
            return;
        }
        for i in 0..total as usize {
            let thread = threads.add(i).read();
            if n < MAX && thread != current && thread_suspend(thread) == 0 {
                keep[n] = thread;
                n += 1;
            }
        }
        for (&thread, row) in keep[..n].iter().zip(&mut frames) {
            let mut state = ThreadState::default();
            let mut count = (size_of::<ThreadState>() / 4) as u32;
            if thread_get_state(thread, 6, ptr::from_mut(&mut state).cast(), &mut count) != 0 {
                continue;
            }
            row[0] = state.pc;
            row[1] = state.x[30];
            let mut fp = state.x[29];
            for ret in &mut row[2..] {
                if fp <= 0x1_0000_0000 {
                    break;
                }
                let Some(pair) = load::<16>(fp) else { break };
                *ret = u64::from_le_bytes(pair[8..].try_into().unwrap());
                fp = u64::from_le_bytes(pair[..8].try_into().unwrap());
            }
        }
        for &thread in &keep[..n] {
            thread_resume(thread);
        }
        for i in 0..total as usize {
            mach_port_deallocate(task, threads.add(i).read());
        }
        vm_deallocate(task, threads.addr(), total as usize * 4);
        mach_port_deallocate(task, current);
    }
    report(|| {
        for (i, row) in frames[..n].iter().enumerate() {
            if !row.iter().any(|&pc| containing(pc).is_some()) {
                continue;
            }
            out!(c"[dm] POLL thread %u:", i as u32);
            location(c"pc", row[0]);
            location(c"lr", row[1]);
            for &ret in row[2..].iter().take_while(|&&a| a != 0) {
                location(c"<", ret)
            }
            out!(c"\n");
        }
    });
}
unsafe extern "C" fn poll_run(_: Ptr) -> Ptr {
    let Some(p) = POLL.get() else {
        return ptr::null_mut();
    };
    let mut at = p.addr;
    if p.heap {
        at = at.wrapping_add(heap_base())
    }
    if p.alias {
        loop {
            let mut base = ptr::null_mut();
            let mut size = 0;
            unsafe { svc_alias_range(&mut base, &mut size) };
            if !base.is_null() {
                at = at.wrapping_add(base as u64);
                break;
            }
            tick();
        }
    }
    let mut old = loop {
        if let Some(v) = read_value(at, p.len) {
            break v;
        }
        tick()
    };
    log!(c"[dm] POLL %#llx + %llu armed, value %#llx", at, p.len, old);
    let mut hits = 0u32;
    loop {
        let Some(value) = read_value(at, p.len) else {
            continue;
        };
        if value == old {
            continue;
        }
        let hit = p.want.is_none_or(|v| v == value);
        if hit && hits < 8 {
            snapshot()
        }
        out!(
            c"[dm] POLL %#llx [%.4fs] %#llx → %#llx\n",
            at,
            elapsed(),
            old,
            value
        );
        old = value;
        if hit {
            if hits < 2 {
                unsafe { svc_thread_dump() }
            }
            hits = hits.saturating_add(1);
        }
    }
}
fn spawn(start: unsafe extern "C" fn(Ptr) -> Ptr) {
    let mut thread = ptr::null_mut();
    unsafe {
        if pthread_create(&mut thread, ptr::null(), start, ptr::null_mut()) == 0 {
            pthread_detach(thread);
        }
    }
}
fn watch_install() {
    if let Some(mut spec) = env(c"DM_PROBE_POLL") {
        let heap = spec.to_bytes().starts_with(b"heap+");
        if heap {
            spec = tail(spec, 5)
        }
        let alias = spec.to_bytes().starts_with(b"alias+");
        if alias {
            spec = tail(spec, 6)
        }
        let (addr, mut rest) = number(spec, 16);
        let mut len = 4;
        if rest.to_bytes().starts_with(b"+") {
            (len, rest) = number(tail(rest, 1), 16)
        }
        let want = rest
            .to_bytes()
            .starts_with(b"=")
            .then(|| number(tail(rest, 1), 16).0);
        if (addr == 0 && !heap && !alias) || len == 0 || len > 8 {
            fatal!(c"[dm] FATAL DM_PROBE_POLL format: [heap+|alias+]<address>[+<length up to 8>][=<value>] (hex)")
        }
        if POLL
            .set(Poll {
                heap,
                alias,
                addr,
                len,
                want,
            })
            .is_ok()
        {
            spawn(poll_run)
        }
    }
    let Some(mut spec) = env(c"DM_PROBE_WATCH") else {
        return;
    };
    let heap = spec.to_bytes().starts_with(b"heap+");
    if heap {
        spec = tail(spec, 5)
    }
    let (at, rest) = number(spec, 16);
    let len = if rest.to_bytes().starts_with(b"+") {
        number(tail(rest, 1), 16).0
    } else {
        8
    };
    if (at == 0 && !heap) || len == 0 {
        fatal!(c"[dm] FATAL DM_PROBE_WATCH format: [heap+]<address>[+<length>] (hex)")
    }
    let page_size = unsafe { getpagesize() } as u64;
    if len > page_size - (at & (page_size - 1)) {
        fatal!(c"[dm] FATAL DM_PROBE_WATCH: the watched bytes must lie in one host page")
    }
    let watch = Watch {
        addr: AtomicU64::new(if heap { 0 } else { at }),
        len,
        page_size,
        relative: heap.then_some(at),
        alias: AtomicU64::new(0),
        armed: AtomicBool::new(false),
        seen: [const { AtomicU64::new(0) }; 16],
    };
    let page = watch.page(at);
    if WATCH.set(watch).is_err() {
        return;
    }
    unsafe { dm_fault_hook_register(watch_fault) };
    spawn(watch_arm);
    if heap {
        log!(
            c"[dm] write watch on heap + %#llx + %#llx (resolved once the game opens its heap)",
            at,
            len
        );
    } else {
        log!(
            c"[dm] write watch on %#llx + %#llx (host page %#llx)",
            at,
            len,
            page
        );
    }
}

// DM_CTL atrace: make a range inaccessible and attribute its first touch per
// page. OnceLock publishes each range before mprotect. The callback only
// reads published ranges and never takes the registration lock.
static RANGES: [OnceLock<(u64, u64)>; 64] = [const { OnceLock::new() }; 64];
static LOGGED: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn atrace_fault(addr: Ptr, write_access: i32, uc: Ptr) -> i32 {
    let a = addr as u64;
    for (i, r) in RANGES.iter().enumerate() {
        let Some(&(lo, hi)) = r.get() else { break };
        if !(lo..hi).contains(&a) {
            continue;
        }
        let pg = unsafe { getpagesize() } as u64;
        // NVN handles tracked writes first. Restoring RW on a read would
        // let the next store bypass its fault hook and leave stale textures.
        let prot = if write_access == 0 && crate::nvn_dirty::write_protected(a as usize) {
            READ
        } else {
            RW
        };
        unsafe { mprotect((a & !(pg - 1)) as Ptr, pg as usize, prot) };
        if LOGGED.fetch_add(1, Relaxed) < 64 {
            let mut buf = [0; 256];
            let access = if write_access != 0 { c"write" } else { c"read" };
            let ss = unsafe { &(*(*uc.cast::<Context>()).machine).ss };
            let mut n = unsafe {
                snprintf(
                    buf.as_mut_ptr(),
                    buf.len(),
                    c"[dm] atrace %s %#llx (range %d +%#llx):".as_ptr(),
                    access.as_ptr(),
                    a,
                    i as i32,
                    a - lo,
                )
            }
            .max(0) as usize;
            for (tag, addr) in [(c"pc", ss.pc), (c"lr", ss.x[30])] {
                if n >= buf.len() {
                    break;
                }
                let dest = buf[n..].as_mut_ptr();
                let left = buf.len() - n;
                let wrote = unsafe {
                    if let Some(m) = containing(addr) {
                        snprintf(
                            dest,
                            left,
                            c" %s=%s+%#llx".as_ptr(),
                            tag.as_ptr(),
                            m.name.as_ptr(),
                            addr.wrapping_sub(m.base),
                        )
                    } else {
                        snprintf(dest, left, c" %s=%#llx".as_ptr(), tag.as_ptr(), addr)
                    }
                };
                n += wrote.max(0) as usize;
            }
            n = n.min(buf.len() - 1);
            buf[n] = b'\n' as c_char;
            unsafe { write(2, buf.as_ptr().cast(), n + 1) };
        }
        return 1;
    }
    0
}
#[unsafe(no_mangle)]
extern "C" fn probe_atrace(lo: u64, len: u64) {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| unsafe { dm_fault_hook_register(atrace_fault) });
    let pg = unsafe { getpagesize() } as u64;
    let lo = lo & !(pg - 1);
    let n = len.wrapping_add(pg - 1) & !(pg - 1);
    if len != 0 {
        for (i, range) in RANGES.iter().enumerate() {
            if range.set((lo, lo.wrapping_add(n))).is_err() {
                continue;
            }
            let rc = unsafe { mprotect(lo as Ptr, n as usize, 0) };
            log!(
                c"[dm] DM_CTL: atrace range %d %#llx + %#llx armed%s",
                i as i32,
                lo,
                n,
                if rc != 0 { c" (mprotect failed)" } else { c"" }.as_ptr()
            );
            return;
        }
    }
    log!(c"[dm] atrace: 64 ranges at most");
}
