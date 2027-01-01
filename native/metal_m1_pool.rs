// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal device setup, shader requests and residency of NVN memory pools.
//! Renderer-owned slots are shared with the teardown and census paths.
//! The pool lock protects all pool pointers except the replay and TLS
//! cache snapshots. A generation change invalidates those snapshots.

use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use crate::metal_spans::{
    Big, CHUNKS, COVERED, Detach, END, MAKE_CHUNK, MAKE_FULL, MAKE_SPAN, Plan, Pool, SHORT, SPAN,
    STRIDE, SUBSUMED, TEXTURE, UNKNOWN, VIRTUAL, WHOLE, bump, feo_pool_detach_next, feo_span_cache,
    feo_span_resolve, feo_vseg_clear_skip, lock, state,
};
use core::{
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    ptr::{self, null, null_mut},
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
        fence,
    },
};

type Text = *const c_char;
type Object = *const c_void;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(text: Text) -> i32;
    fn snprintf(out: *mut c_char, n: usize, fmt: Text, ...) -> i32;
    fn calloc(count: usize, bytes: usize) -> *mut u8;
    fn realloc(p: Id, size: usize) -> Id;
    fn free(p: Id);
    fn getpagesize() -> i32;
    fn usleep(micros: u32) -> i32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn objc_retain(obj: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, obj: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(p: Id);
}

struct Autorelease(Id);
impl Autorelease {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Autorelease {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

macro_rules! fatal {
    ($fmt:literal $(,$value:expr)* $(,)?) => {{
        dm_log(concat!("[dm] [nvn-mtl] FATAL ",$fmt,"\0").as_ptr().cast() $(,$value)*);
        std::process::abort()
    }};
}

// The teardown code frees the table while holding the list lock. Keep
// publication independent of disk I/O: known keys never wait for append.
#[repr(C)]
struct Want {
    env: Text,
    list_lock: [u64; 8],
    append_lock: [u64; 8],
    keys: Keys,
    torn: i32,
    warned: i32,
}
#[repr(C)]
struct Keys {
    table: *mut u64,
    len: usize,
    cap: usize,
    zero: i32,
    loaded: i32,
}
const _: () = assert!(size_of::<Want>() == 176);
unsafe extern "C" {
    fn pthread_mutex_lock(lock: Id) -> i32;
    fn pthread_mutex_unlock(lock: Id) -> i32;
    fn fopen(name: Text, mode: Text) -> Id;
    fn fclose(f: Id) -> i32;
    fn fgets(buf: *mut c_char, size: i32, f: Id) -> *mut c_char;
    fn open(name: Text, flags: i32, ...) -> i32;
    fn write(fd: i32, bytes: Object, len: usize) -> isize;
    fn close(fd: i32) -> i32;
    fn __error() -> *mut i32;
    fn strerror(err: i32) -> *mut c_char;
}

fn hex(bytes: &[u8]) -> Option<u64> {
    if bytes.len() != 16 {
        return None;
    }
    bytes.iter().try_fold(0u64, |v, &b| {
        (b as char).to_digit(16).map(|n| (v << 4) | u64::from(n))
    })
}
const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;
impl Keys {
    fn put(&mut self, k: u64) -> bool {
        let mut index = (k.wrapping_mul(GOLDEN) >> 20) as usize & (self.cap - 1);
        loop {
            let slot = unsafe { &mut *self.table.add(index) };
            if *slot == k {
                return false;
            }
            if *slot == 0 {
                *slot = k;
                self.len += 1;
                return true;
            }
            index = (index + 1) & (self.cap - 1);
        }
    }
    fn insert(&mut self, k: u64) -> bool {
        if k == 0 {
            return core::mem::replace(&mut self.zero, 1) == 0;
        }
        if self.len >= self.cap / 2 {
            let old = self.table;
            let cap = self.cap;
            self.cap = (cap * 2).max(256);
            self.len = 0;
            unsafe {
                self.table = calloc(self.cap, 8).cast();
                if self.table.is_null() {
                    fatal!(
                        "no memory for the shader key list (%zu bytes)",
                        self.cap * 8
                    );
                }
                for i in 0..cap {
                    let key = *old.add(i);
                    if key != 0 {
                        self.put(key);
                    }
                }
                free(old.cast());
            }
        }
        self.put(k)
    }
    unsafe fn load(&mut self, path: Text) -> i32 {
        let mut torn = false;
        unsafe {
            let f = fopen(path, c"r".as_ptr());
            if !f.is_null() {
                let mut line = [0; 64];
                while !fgets(line.as_mut_ptr(), 64, f).is_null() {
                    let bytes = CStr::from_ptr(line.as_ptr()).to_bytes();
                    let end = bytes.iter().position(|&b| b == b'\r' || b == b'\n');
                    torn = end.is_none();
                    if let Some(n) = end
                        && let Some(k) = hex(&bytes[..n])
                    {
                        self.insert(k);
                    }
                }
                fclose(f);
            }
        }
        self.loaded = 1;
        torn.into()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shader_want(w: *mut Want, key: Text, missing: i32) {
    if key.is_null() {
        return;
    }
    unsafe {
        let path = getenv((*w).env);
        if path.is_null() || *path == 0 {
            return;
        }
        let bytes = CStr::from_ptr(key).to_bytes();
        let Some(rest) = bytes.get(16..) else { return };
        if !rest.is_empty() && (rest[0] != b'_' || (missing != 0 && rest != b"_b")) {
            return;
        }
        let Some(k) = hex(&bytes[..16]) else { return };
        let list = (&raw mut (*w).list_lock).cast();
        pthread_mutex_lock(list);
        let keys = &mut (*w).keys;
        if keys.loaded == 0 {
            (*w).torn = keys.load(path);
        }
        let fresh = keys.insert(k);
        pthread_mutex_unlock(list);
        if !fresh {
            return;
        }

        let append = (&raw mut (*w).append_lock).cast();
        pthread_mutex_lock(append);
        let mut line = [b'\n'; 18];
        line[1..17].copy_from_slice(&bytes[..16]);
        let data = &line[usize::from((*w).torn == 0)..];
        // Darwin O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC. A single
        // write keeps simultaneous hosts from interleaving their lines.
        let fd = open(path, 1 | 0x200 | 8 | 0x0100_0000, 0o644i32);
        let n = if fd < 0 {
            -1
        } else {
            write(fd, data.as_ptr().cast(), data.len())
        };
        let err = *__error();
        if fd >= 0 {
            close(fd);
        }
        if n == data.len() as isize {
            (*w).torn = 0;
        } else {
            if n > 0 {
                (*w).torn = 1;
            }
            if (*w).warned == 0 {
                (*w).warned = 1;
                let reason = if n < 0 {
                    strerror(err).cast_const()
                } else {
                    c"short write".as_ptr()
                };
                dm_log(
                    c"[dm] [nvn-mtl] [RED] cannot add shader key %.16s to %s: %s".as_ptr(),
                    key,
                    path,
                    reason,
                );
            }
        }
        pthread_mutex_unlock(append);
    }
}

// ARC owns the slots. Every new* result is +1 and is released after
// objc_storeStrong transfers the reference to the renderer.
unsafe fn install(slot: *mut Id, object: Owned) -> Id {
    unsafe { objc_storeStrong(slot, object.0) }
    object.0
}
unsafe fn new(class: &CStr) -> Owned {
    unsafe { Owned(send!(objc_getClass(class.as_ptr()),c"new";Id)) }
}
unsafe fn error_string(error: Id) -> Text {
    unsafe {
        let description = send!(error,c"localizedDescription";Id);
        let s = send!(description,c"UTF8String";Text);
        if s.is_null() { c"".as_ptr() } else { s }
    }
}

#[repr(C)]
struct Device {
    device: *mut Id,
    classic_queue: *mut Id,
    readbacks: *mut Id,
    feedback: *mut Id,
    present_feedback: *mut Id,
    feedback_key: Id,
    main_queue: *mut Id,
    present_queue: *mut Id,
    residency: [*mut Id; 3],
    copy_buffers: [*mut Id; 3],
    copy_events: [*mut Id; 2],
    allocators: [*mut Id; 3],
    present_buffers: *mut Id,
    tables: [*mut Id; 6],
    uniforms: *mut Id,
    event: *mut Id,
    replay_event: *mut Id,
    keep: *mut Id,
    link: *mut i32,
    link_env: *const AtomicI32,
    latency: *mut i32,
    check: *mut i32,
    classic: *mut i32,
    classic_ok: *const AtomicI32,
    allocator_count: *mut i32,
    mode: *mut i32,
    vt_valid: *mut u32,
    vt_stride_valid: *mut u32,
    ft_valid: *mut u32,
    dirty: *mut u32,
    deswizzle: *mut i32,
    rtz: *mut i32,
    switch_mode: unsafe extern "C" fn(Text, i32) -> i32,
    pressure: unsafe extern "C" fn(),
    record_table: unsafe extern "C" fn(Id) -> Id,
    resident: unsafe extern "C" fn(Id),
    clear_lib: unsafe extern "C" fn() -> Id,
    clear_pipeline: unsafe extern "C" fn(Id) -> Id,
    command: unsafe extern "C" fn() -> Id,
    gpu_keep: unsafe extern "C" fn(),
    fallback: unsafe extern "C" fn(),
}
const _: () = assert!(size_of::<Device>() == 424);
unsafe extern "C" {
    static feo_m1_device: Device;
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn dispatch_group_create() -> Id;
    fn dispatch_queue_attr_make_with_qos_class(attr: Id, qos: u32, priority: i32) -> Id;
    fn dispatch_queue_create(label: Text, attr: Id) -> Id;
    fn dispatch_queue_set_specific(
        queue: Id,
        key: Id,
        value: Id,
        drop: Option<unsafe extern "C" fn(Id)>,
    );
    fn front_mac_present_queue_mode(e: Text, mac: i32) -> i32;
    fn dm_session_events_end_boot_failed();
    fn nvn_deswz_gpu_init(device: Id) -> i32;
    fn mtl_res_counts(tick: u32, why: Text);
    fn dm_res_report_register(callback: Option<unsafe extern "C" fn(u32, Text)>);
    fn mtl_wait_state_dump();
    fn crash_set_wait_dump(callback: Option<unsafe extern "C" fn()>);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn present_queue_mode() -> i32 {
    unsafe {
        let d = &feo_m1_device;
        if *d.mode != -2 {
            return *d.mode;
        }
        let name = c"DM_PRESENT_QUEUE".as_ptr();
        let value = getenv(name);
        let parsed = front_mac_present_queue_mode(value, 1);
        *d.mode = if parsed == 2 {
            (d.switch_mode)(name, 0)
        } else {
            if parsed == -1
                && !value.is_null()
                && !matches!(CStr::from_ptr(value).to_bytes(), b"" | b"auto" | b"0")
            {
                dm_log(
                    c"[dm] [nvn-mtl] [RED] DM_PRESENT_QUEUE=%s: auto, 0, 1 or ab; using auto"
                        .as_ptr(),
                    value,
                );
            }
            parsed
        };
        match *d.mode {
            -1 => dm_log(c"[dm] [nvn-mtl] present: auto queue policy (a queue of its own in external opaque fullscreen; DM_PRESENT_QUEUE=0/1 overrides)".as_ptr()),
            1 => dm_log(c"[dm] [nvn-mtl] present: a queue of its own (reuses present snapshots directly; copies other presents on the game's queue) (DM_PRESENT_QUEUE)".as_ptr()),
            2.. => dm_log(c"[dm] [nvn-mtl] present: alternating between a queue of its own and the game's queue (DM_AB) (DM_PRESENT_QUEUE)".as_ptr()),
            _ => {}
        }
        *d.mode
    }
}

impl Device {
    unsafe fn queue(&self, label: &CStr, feedback: *mut Id, error: &mut Id) -> Owned {
        unsafe {
            if (*feedback).is_null() {
                // Serial user-interactive feedback, separate for game and display.
                let attr = dispatch_queue_attr_make_with_qos_class(null_mut(), 0x21, 0);
                let q = install(feedback, Owned(dispatch_queue_create(label.as_ptr(), attr)));
                dispatch_queue_set_specific(q, self.feedback_key, self.feedback_key, None);
            }
            let desc = new(c"MTL4CommandQueueDescriptor");
            send!(desc.0,c"setFeedbackQueue:",Id=>*feedback;());
            let result = Owned(
                send!(*self.device,c"newMTL4CommandQueueWithDescriptor:error:",Id=>desc.0,*mut Id=>error;Id),
            );
            // Metal assigns the feedback queue without retaining it, but
            // releases it on descriptor deallocation.
            send!(desc.0,c"setFeedbackQueue:",Id=>null_mut();());
            result
        }
    }

    unsafe fn metal4(&self, error: &mut Id) -> Result<(), &'static CStr> {
        unsafe {
            if !getenv(c"DM_TEST_NO_METAL4".as_ptr()).is_null() {
                return Err(c"DM_TEST_NO_METAL4");
            }
            if !send!(*self.device,c"supportsFamily:",usize=>5002;bool) {
                return Err(c"no Metal 4 GPU family");
            }
            let desc = new(c"MTLResidencySetDescriptor");
            for (slot, capacity) in self.residency.into_iter().zip([4096, 32, 8]) {
                send!(desc.0,c"setInitialCapacity:",usize=>capacity;());
                let set = Owned(
                    send!(*self.device,c"newResidencySetWithDescriptor:error:",Id=>desc.0,*mut Id=>error;Id),
                );
                if install(slot, set).is_null() {
                    return Err(c"failed to create the MTLResidencySet");
                }
            }
            let queue = self.queue(c"dm.nvn.mtl4-feedback", self.feedback, error);
            if install(self.main_queue, queue).is_null() {
                return Err(c"failed to create the MTL4CommandQueue");
            }
            Ok(())
        }
    }

    unsafe fn allocators(&self) {
        unsafe {
            *self.allocator_count = 3;
            for i in 0..3usize {
                let mut error = null_mut();
                let mut desc = new(c"MTL4CommandAllocatorDescriptor");
                let label = |present: bool| {
                    let name = if present {
                        "nvn-mtl present allocator"
                    } else {
                        "nvn-mtl allocator"
                    };
                    let name = format!("{name} {i}\0");
                    string(CStr::from_bytes_with_nul_unchecked(name.as_bytes()))
                };
                send!(desc.0,c"setLabel:",Id=>label(false);());
                for (j, kind) in [c"", c"upload ", c"present "].into_iter().enumerate() {
                    if j == 2 {
                        desc = new(c"MTL4CommandAllocatorDescriptor");
                        send!(desc.0,c"setLabel:",Id=>label(true);());
                    }
                    let a = Owned(
                        send!(*self.device,c"newCommandAllocatorWithDescriptor:error:",Id=>desc.0,*mut Id=>&mut error;Id),
                    );
                    if install(self.allocators[j].add(i), a).is_null() {
                        fatal!(
                            "failed to create %sMTL4CommandAllocator[%d]: %s",
                            kind.as_ptr(),
                            i as i32,
                            error_string(error)
                        );
                    }
                }
                if install(
                    self.present_buffers.add(i),
                    Owned(send!(*self.device,c"newCommandBuffer";Id)),
                )
                .is_null()
                {
                    fatal!("failed to create present MTL4CommandBuffer[%d]", i as i32);
                }
            }
        }
    }

    unsafe fn arguments(&self) {
        unsafe {
            let mut desc = new(c"MTL4ArgumentTableDescriptor");
            send!(desc.0,c"setMaxBufferBindCount:",usize=>31;());
            send!(desc.0,c"setMaxTextureBindCount:",usize=>1;());
            send!(desc.0,c"setSupportAttributeStrides:",bool=>true;());
            let mut error = null_mut();
            let stages = [
                c"vertex",
                c"fragment",
                c"compute",
                c"object",
                c"upload compute",
                c"present",
            ];
            for (i, name) in stages.into_iter().enumerate() {
                if i == 1 {
                    send!(desc.0,c"setSupportAttributeStrides:",bool=>false;());
                    *self.vt_valid = 0;
                    *self.vt_stride_valid = 0;
                    *self.ft_valid = 0;
                    *self.dirty = 0xffff;
                }
                if i == 5 {
                    desc = new(c"MTL4ArgumentTableDescriptor");
                    send!(desc.0,c"setMaxTextureBindCount:",usize=>1;());
                    send!(desc.0,c"setMaxSamplerStateBindCount:",usize=>1;());
                    send!(desc.0,c"setMaxBufferBindCount:",usize=>1;());
                }
                let table = Owned(
                    send!(*self.device,c"newArgumentTableWithDescriptor:error:",Id=>desc.0,*mut Id=>&mut error;Id),
                );
                let table = if i < 4 {
                    Owned((self.record_table)(table.0))
                } else {
                    table
                };
                if install(self.tables[i], table).is_null() {
                    fatal!(
                        "failed to create the %s argument table: %s",
                        name.as_ptr(),
                        error_string(error)
                    );
                }
            }
            for i in 0..3 {
                let b = Owned(
                    send!(*self.device,c"newBufferWithLength:options:",usize=>64,usize=>0;Id),
                );
                let b = install(self.uniforms.add(i), b);
                if b.is_null() {
                    fatal!("failed to create present UV buffer[%d]", i as i32);
                }
                (self.resident)(b);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn present_queue_ensure() -> i32 {
    unsafe {
        let d = &feo_m1_device;
        if !(*d.present_queue).is_null() {
            return 1;
        }
        if (*d.main_queue).is_null() || *d.classic != 0 {
            return 0;
        }
        let mut error = null_mut();
        let queue = d.queue(
            c"dm.nvn.mtl4-present-feedback",
            d.present_feedback,
            &mut error,
        );
        if queue.0.is_null() {
            dm_log(c"[dm] [nvn-mtl] [RED] present: no queue of its own (%s); presents stay on the game's queue".as_ptr(), error_string(error));
            *d.mode = 0;
            return 0;
        }
        for (i, slot) in d.copy_buffers.into_iter().enumerate() {
            if install(slot, Owned(send!(*d.device,c"newCommandBuffer";Id))).is_null() {
                fatal!(
                    "failed to create the present copy's MTL4CommandBuffer[%d]",
                    i as i32
                );
            }
        }
        for slot in d.copy_events {
            if install(slot, Owned(send!(*d.device,c"newSharedEvent";Id))).is_null() {
                fatal!("failed to create the present queue events");
            }
        }
        install(d.present_queue, queue);
        1
    }
}

// Probe all four transitions in one RGBA16Float pixel: normal, boundary,
// subnormal, and finite overflow. A failed probe leaves the guard enabled.
const F16_INPUT: [u32; 4] = [0x3f80_1800, 0x387f_f000, 0x3340_0000, 0x4788_b800];
const F16_TRUNCATED: [u16; 4] = [0x3c00, 0x03ff, 0x0000, 0x7bff];
#[repr(C)]
struct Region {
    origin: [usize; 3],
    size: [usize; 3],
}

unsafe fn color0(desc: Id) -> Id {
    unsafe {
        let attachments = send!(desc,c"colorAttachments";Id);
        send!(attachments,c"objectAtIndexedSubscript:",usize=>0;Id)
    }
}
unsafe fn probe(d: &Device) {
    const RGBA16_FLOAT: usize = 115;
    let _pool = Autorelease::new();
    unsafe {
        let library = Owned((d.clear_lib)());
        if library.0.is_null() {
            return;
        }
        let desc = new(c"MTLRenderPipelineDescriptor");
        let vs = Owned(send!(library.0,c"newFunctionWithName:",Id=>string(c"clr_vs");Id));
        let fs = Owned(send!(library.0,c"newFunctionWithName:",Id=>string(c"clr_fs_0_float");Id));
        send!(desc.0,c"setVertexFunction:",Id=>vs.0;());
        send!(desc.0,c"setFragmentFunction:",Id=>fs.0;());
        send!(color0(desc.0),c"setPixelFormat:",usize=>RGBA16_FLOAT;());
        let pipeline = Owned((d.clear_pipeline)(desc.0));
        if pipeline.0.is_null() {
            return;
        }
        let texture_desc = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),
            c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
            usize=>RGBA16_FLOAT,usize=>1,usize=>1,bool=>false;Id);
        send!(texture_desc,c"setUsage:",usize=>4;());
        send!(texture_desc,c"setStorageMode:",usize=>0;());
        let target = Owned(send!(*d.device,c"newTextureWithDescriptor:",Id=>texture_desc;Id));
        let command = Owned((d.command)());
        if target.0.is_null() || command.0.is_null() {
            return;
        }
        let pass = new(c"MTLRenderPassDescriptor");
        let attachment = color0(pass.0);
        send!(attachment,c"setTexture:",Id=>target.0;());
        send!(attachment,c"setLoadAction:",usize=>2;());
        send!(attachment,c"setStoreAction:",usize=>1;());
        let enc = send!(command.0,c"renderCommandEncoderWithDescriptor:",Id=>pass.0;Id);
        let zero = 0.0f32;
        send!(enc,c"setRenderPipelineState:",Id=>pipeline.0;());
        send!(enc,c"setVertexBytes:length:atIndex:",*const f32=>&zero,usize=>4,usize=>0;());
        send!(enc,c"setFragmentBytes:length:atIndex:",*const u32=>F16_INPUT.as_ptr(),usize=>16,usize=>0;());
        send!(enc,c"drawPrimitives:vertexStart:vertexCount:",usize=>3,usize=>0,usize=>3;());
        send!(enc,c"endEncoding";());
        send!(command.0,c"commit";());
        send!(command.0,c"waitUntilCompleted";());
        if send!(command.0,c"status";usize) != 4 {
            return;
        }
        let mut h = [0u16; 4];
        let region = Region {
            origin: [0; 3],
            size: [1; 3],
        };
        send!(target.0,c"getBytes:bytesPerRow:fromRegion:mipmapLevel:",*mut u16=>h.as_mut_ptr(),usize=>8,Region=>region,usize=>0;());
        *d.rtz = (h == F16_TRUNCATED).into();
        let result = if *d.rtz != 0 {
            c"toward zero (shader guard skipped)"
        } else {
            c"not toward zero (DMSH_ROUND_F16 enabled)"
        };
        let [r, g, b, a] = h.map(u32::from);
        dm_log(c"[dm] [nvn-mtl] f16 ROP probe: hardware converts float32 -> RGBA16F %s (got %#x %#x %#x %#x)".as_ptr(), result.as_ptr(), r, g, b, a);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_initialize() {
    unsafe {
        let d = &feo_m1_device;
        let link = getenv(c"DM_PRESENT_LINK".as_ptr());
        *d.link = match if link.is_null() { 1 } else { atoi(link) } {
            n @ 0..=2 => n,
            _ => 1,
        };
        (*d.link_env).store(i32::from(!link.is_null()), SeqCst);
        let latency = getenv(c"DM_PRESENT_LATENCY".as_ptr());
        if !latency.is_null() && atoi(latency) > 0 {
            *d.latency = atoi(latency);
        }
        *d.check = i32::from(!getenv(c"DM_RES_CHECK".as_ptr()).is_null());
        let device = install(d.device, Owned(MTLCreateSystemDefaultDevice()));
        if device.is_null() {
            fatal!("no Metal device");
        }
        if !send!(device,c"hasUnifiedMemory";bool) {
            fatal!("needs a unified-memory device (zero-copy memory pools)");
        }
        let selector = sel_registerName(c"setShouldMaximizeConcurrentCompilation:".as_ptr());
        if send!(device,c"respondsToSelector:",Id=>selector;bool) {
            let mc = getenv(c"DM_MTL_MAX_CONCURRENT_COMPILE".as_ptr());
            let enabled = mc.is_null() || *mc == 0 || atoi(mc) != 0;
            send!(device,c"setShouldMaximizeConcurrentCompilation:",bool=>enabled;());
        }
        (d.pressure)();
        install(d.classic_queue, Owned(send!(device,c"newCommandQueue";Id)));
        install(d.readbacks, Owned(dispatch_group_create()));
        let name = send!(send!(device,c"name";Id),c"UTF8String";Text);
        let mut error = null_mut();
        if let Err(reason) = d.metal4(&mut error) {
            let message = error_string(error);
            let separator = if *message == 0 { c"" } else { c": " };
            if (*d.classic_ok).load(Relaxed) == 0 {
                dm_session_events_end_boot_failed();
                fatal!(
                    "the Metal device %s has no Metal 4 (%s%s%s), which the NVN layer needs; a virtual Mac's paravirtualized GPU has none",
                    name,
                    reason.as_ptr(),
                    separator.as_ptr(),
                    message
                );
            }
            // Classic GL/Vulkan shader capture can run on virtual Macs.
            for slot in d.residency {
                objc_storeStrong(slot, null_mut());
            }
            objc_storeStrong(d.main_queue, null_mut());
            *d.classic = 1;
            install(d.event, Owned(send!(device,c"newSharedEvent";Id)));
            install(d.keep, new(c"NSMutableArray"));
            dm_log(c"[dm] [nvn-mtl] [RED] Metal device %s has no Metal 4 (%s%s%s): the classic part only, nothing is presented (enough for a run-time shader capture)".as_ptr(), name,reason.as_ptr(),separator.as_ptr(),message);
            return;
        }
        if !send!(device,c"supportsBCTextureCompression";bool) {
            dm_session_events_end_boot_failed();
            fatal!(
                "the Metal device %s has no BC texture formats, which the games' textures use and the host does not decompress: an iPhone needs an A17 Pro or later, an iPad an M1 or later",
                name
            );
        }
        crash_set_wait_dump(Some(mtl_wait_state_dump));
        d.allocators();
        if present_queue_mode() > 0 {
            present_queue_ensure();
        }
        d.arguments();
        install(d.event, Owned(send!(device,c"newSharedEvent";Id)));
        install(d.replay_event, Owned(send!(device,c"newSharedEvent";Id)));
        install(d.keep, new(c"NSMutableArray"));
        *d.deswizzle = (nvn_deswz_gpu_init(device) == 0).into();
        dm_res_report_register(Some(mtl_res_counts));
        if *d.deswizzle == 0 {
            dm_log(c"[dm] [nvn-mtl] [RED] GPU deswizzle init failed; swizzled textures fall back to the CPU".as_ptr());
        }
        dm_log(c"[dm] [nvn-mtl] Metal device %s".as_ptr(), name);
        probe(d);
        (d.gpu_keep)();
        (d.fallback)();
    }
}

// One thread owns the replay cache. Looking up its thread register avoids
// a call to Darwin's TLS resolver on every vertex/uniform binding.
#[unsafe(no_mangle)]
static feo_pc_replay_tp: AtomicUsize = AtomicUsize::new(0);
static REPLAY_GENERATION: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
fn thread_pointer() -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        let tp: usize;
        unsafe {
            core::arch::asm!("mrs {}, tpidrro_el0", out(reg) tp, options(pure, nomem, nostack, preserves_flags))
        }
        tp & !7
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        unsafe extern "C" {
            fn pthread_self() -> usize;
        }
        unsafe { pthread_self() }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_pc_claim() {
    feo_pc_replay_tp.store(thread_pointer(), Relaxed);
}
#[inline]
fn replay() -> bool {
    thread_pointer() == feo_pc_replay_tp.load(Relaxed)
}
#[inline]
fn generation(rep: bool) -> u64 {
    let g = unsafe { (*state().generation).load(Relaxed) };
    if !rep || g != REPLAY_GENERATION.load(Relaxed) {
        fence(Acquire);
        if rep {
            REPLAY_GENERATION.store(g, Relaxed);
        }
    }
    g
}
#[unsafe(no_mangle)]
extern "C" fn pool_gen_cur() -> u64 {
    generation(replay())
}

#[repr(C)]
#[derive(Copy, Clone)]
struct Entry {
    lo: u64,
    hi: u64,
    base: u64,
    buffer: Object,
    gpu: u64,
    len: u64,
    vgen: u64,
    end: u64,
    reach: i32,
    flags: u32,
    whole: u8,
}
const _: () = assert!(size_of::<Entry>() == 80 && core::mem::offset_of!(Entry, whole) == 72);

impl Entry {
    const EMPTY: Self = Self {
        lo: 0,
        hi: 0,
        base: 0,
        buffer: null(),
        gpu: 0,
        len: 0,
        vgen: 0,
        end: 0,
        reach: 0,
        flags: 0,
        whole: 0,
    };

    #[inline]
    fn holds(&self, addr: u64, len: u64) -> bool {
        if len != UNKNOWN {
            return addr.checked_add(len).is_some_and(|end| end <= self.end);
        }
        !matches!(self.reach, SHORT | SPAN)
            && (self.vgen == 0
                || self.vgen == unsafe { (*state().buffer_generation).load(Acquire) })
    }
    #[inline]
    fn accepts(&self, addr: u64, len: u64) -> bool {
        self.lo <= addr && addr < self.hi && self.holds(addr, len)
    }
    fn capture(pool: &Pool, bounds: &Bounds, whole: i32) -> Self {
        let (lo, hi, end, reach, whole) = if bounds.reach >= 0 && bounds.hi > bounds.lo {
            (bounds.lo, bounds.hi, bounds.hi, bounds.reach, whole)
        } else {
            (pool.lo, pool.hi, pool.end, pool.reach, ordinary(pool))
        };
        // A bounded lookup is independent of live NVNbuffer registration.
        let vgen = if pool.flags & VIRTUAL != 0 || (pool.reach == SHORT && reach == END) {
            unsafe { (*state().buffer_generation).load(Relaxed) }
        } else {
            0
        };
        Self {
            lo,
            hi,
            base: pool.base,
            buffer: pool.buffer,
            gpu: pool.gpu,
            len: pool.len,
            vgen,
            end,
            reach,
            flags: pool.flags,
            whole: (whole != 0).into(),
        }
    }
}
fn ordinary(p: &Pool) -> i32 {
    (p.flags & VIRTUAL == 0 && matches!(p.reach, WHOLE | END)).into()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pc_holds(c: &Entry, addr: u64, len: u64) -> i32 {
    c.holds(addr, len).into()
}

const BITS: u32 = 10;
const SLOTS: usize = 1 << BITS;
const RECENT: usize = 8;
#[repr(C, align(128))]
struct Cache {
    generation: u64,
    next: u32,
    last: Entry,
    pages: [u64; SLOTS / 64],
    regions: [u64; SLOTS / 64],
    recent: [Entry; RECENT],
    page: [Entry; SLOTS],
    region: [Entry; SLOTS],
}

impl Cache {
    const EMPTY: Self = Self {
        generation: 0,
        next: 0,
        last: Entry::EMPTY,
        pages: [0; SLOTS / 64],
        regions: [0; SLOTS / 64],
        recent: [Entry::EMPTY; RECENT],
        page: [Entry::EMPTY; SLOTS],
        region: [Entry::EMPTY; SLOTS],
    };
    #[inline]
    fn slot(addr: u64, shift: u32) -> usize {
        ((addr >> shift).wrapping_mul(GOLDEN) >> (64 - BITS)) as usize
    }
    #[inline]
    fn get(&mut self, gen_now: u64, addr: u64, len: u64) -> *const Entry {
        if self.generation != gen_now {
            return null();
        }
        if self.last.accepts(addr, len) {
            return &self.last;
        }
        let w = Self::slot(addr, 16);
        let region = &mut self.region[w];
        let region_bit = 1 << (w & 63);
        if self.regions[w / 64] & region_bit != 0 && region.accepts(addr, len) {
            self.last = *region;
            return region;
        }
        let i = Self::slot(addr, 12);
        let page = &mut self.page[i];
        let page_bit = 1 << (i & 63);
        if self.pages[i / 64] & page_bit == 0 || !page.accepts(addr, len) {
            let Some(match_) = self.recent.iter().find(|e| e.accepts(addr, len)) else {
                return null();
            };
            *page = *match_;
            self.pages[i / 64] |= page_bit;
        }
        *region = *page;
        self.regions[w / 64] |= region_bit;
        self.last = *page;
        page
    }
    fn put(&mut self, gen_now: u64, addr: u64, entry: Entry) {
        if self.generation != gen_now {
            // Changes to sparse runs invalidate both tables. Clear their
            // two 128-byte validity masks instead of 160 KiB of entries.
            // Unset bits guard every access to a stale borrowed buffer.
            self.recent.fill(Entry::EMPTY);
            self.pages.fill(0);
            self.regions.fill(0);
            self.generation = gen_now;
        }
        self.last = entry;
        let i = Self::slot(addr, 12);
        let w = Self::slot(addr, 16);
        self.page[i] = entry;
        self.region[w] = entry;
        self.pages[i / 64] |= 1 << (i & 63);
        self.regions[w / 64] |= 1 << (w & 63);
        self.recent[self.next as usize % RECENT] = entry;
        self.next = self.next.wrapping_add(1);
    }
}

static mut REPLAY_CACHE: Cache = Cache::EMPTY;
thread_local! {
    static LOCAL_CACHE: UnsafeCell<Cache> = const { UnsafeCell::new(Cache::EMPTY) };
}

#[inline(never)]
fn thread_cache() -> *mut Cache {
    LOCAL_CACHE.with(UnsafeCell::get)
}

#[inline]
fn cache(rep: bool) -> *mut Cache {
    if rep {
        &raw mut REPLAY_CACHE
    } else {
        thread_cache()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pc_get(addr: u64, len: u64) -> *const Entry {
    let rep = replay();
    let table = cache(rep);
    unsafe { (*table).get(generation(rep), addr, len) }
}

// Many writers publish pool/texture/sampler changes. A generation seen
// before its payload, or overwritten during the read, means a full rebuild.
const HISTORY: usize = 32768;
const POOL_CHANGE: i32 = 2;
struct Note {
    sequence: AtomicU64,
    what: AtomicU64,
}
static CHANGES: [Note; HISTORY] = [const {
    Note {
        sequence: AtomicU64::new(0),
        what: AtomicU64::new(0),
    }
}; HISTORY];

#[unsafe(no_mangle)]
extern "C" fn reg_bump(id: i32, kind: i32) {
    let g = unsafe { (*ops().registration).fetch_add(1, SeqCst) }.wrapping_add(1);
    let note = &CHANGES[g as usize % HISTORY];
    note.sequence.store(0, Relaxed);
    fence(Release);
    note.what
        .store(u64::from(id as u32) | ((kind as u64) << 32), Relaxed);
    note.sequence.store(g, Release);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn reg_read(g: u64, id: *mut i32, kind: *mut i32) -> i32 {
    let note = &CHANGES[g as usize % HISTORY];
    if note.sequence.load(Acquire) != g {
        return 0;
    }
    let what = note.what.load(Relaxed);
    fence(Acquire);
    if note.sequence.load(Relaxed) != g {
        return 0;
    }
    unsafe {
        *id = what as i32;
        *kind = (what >> 32) as i32;
    }
    1
}

// State shared with metal_spans lives in feo_spans. These additional
// slots belong to pool publication, object lifetime and diagnostics.
#[repr(C)]
struct Ranges {
    data: *mut Id,
    count: *mut usize,
    capacity: *mut usize,
}
#[repr(C)]
struct Ops {
    registration: *const AtomicU64,
    addresses: Ranges,
    touches: Ranges,
    raw_table: *const i32,
    capacity: *mut i32,
    order_capacity: *mut i32,
    adds: *mut u64,
    keep: *mut Id,
    dead: *mut Id,
    retire_lock: *mut u32,
    retire: *mut Id,
    retire_count: *const AtomicU32,
    open: *const AtomicU64,
    committed: *const AtomicU64,
    between: *const Option<unsafe extern "C" fn()>,
    upload: unsafe extern "C" fn() -> i32,
    allocate: unsafe extern "C" fn(u64, u64) -> Id,
    resident: unsafe extern "C" fn(Id),
    commit: unsafe extern "C" fn(),
    defer: unsafe extern "C" fn(Id, u64),
    drop_pool: unsafe extern "C" fn(Object),
    drop_range: unsafe extern "C" fn(u64, u64),
    drain: unsafe extern "C" fn(),
    can_drain: unsafe extern "C" fn() -> i32,
    promote: unsafe extern "C" fn(Object, Text),
}
const _: () = assert!(size_of::<Ops>() == 232);
unsafe extern "C" {
    static feo_m1_pool: Ops;
    fn mtl_init();
    fn feo_pool_overlaps(data: Object, n: usize, lo: u64, hi: u64) -> i32;
    fn feo_pool_update(
        data: *mut Id,
        n: *mut usize,
        cap: *mut usize,
        lo: u64,
        hi: u64,
        touch: i32,
        remove: i32,
    ) -> i32;
    fn feo_pidx_sort(
        pools: *const Pool,
        n: i32,
        order: *mut *mut i32,
        high: *mut *mut u64,
        cap: *mut i32,
    );
    fn feo_pidx_insert(
        pools: *const Pool,
        n: i32,
        order: *mut *mut i32,
        high: *mut *mut u64,
        cap: *mut i32,
        id: i32,
    );
    fn feo_pidx_remove(
        pools: *const Pool,
        n: i32,
        order: *mut i32,
        high: *mut u64,
        rm: i32,
        last: i32,
    ) -> i32;
    fn feo_pidx_first_base_overlap(pools: *const Pool, n: i32, order: *const i32, lo: u64) -> i32;
    fn vrange_put(t: Id, key: u64, pool: Object, lo: u64, hi: u64) -> i32;
    fn vrange_overlaps(t: Object, lo: u64, hi: u64) -> i32;
    fn vrange_covers(t: Object, lo: u64, hi: u64) -> i32;
    static mach_task_self_: u32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
    fn vm_region_64(
        task: u32,
        address: *mut usize,
        size: *mut usize,
        flavor: i32,
        info: *mut i32,
        count: *mut u32,
        obj: *mut u32,
    ) -> i32;
}
fn ops() -> &'static Ops {
    unsafe { &feo_m1_pool }
}
unsafe fn slot(id: i32) -> *mut Pool {
    unsafe { (*state().pools).add(id as usize) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pidx_sort() {
    let s = state();
    unsafe {
        if *s.valid == 0 {
            feo_pidx_sort(
                *s.pools,
                *s.count,
                s.order.cast_mut().cast(),
                s.max_hi.cast_mut().cast(),
                ops().order_capacity,
            );
            *s.valid = 1;
        }
    }
}
unsafe fn index_insert(i: i32) {
    let s = state();
    unsafe {
        if *s.valid != 0 {
            feo_pidx_insert(
                *s.pools,
                *s.count,
                s.order.cast_mut().cast(),
                s.max_hi.cast_mut().cast(),
                ops().order_capacity,
                i,
            );
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pidx_before_swap_remove_locked(rm: i32, last: i32) {
    let s = state();
    unsafe {
        if *s.valid != 0 {
            *s.valid = feo_pidx_remove(
                *s.pools,
                *s.count,
                (*s.order).cast_mut(),
                (*s.max_hi).cast_mut(),
                rm,
                last,
            );
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pidx_first_base_overlap(lo: u64) -> i32 {
    let s = state();
    unsafe { feo_pidx_first_base_overlap(*s.pools, *s.count, *s.order, lo) }
}
impl Ranges {
    unsafe fn overlaps(&self, lo: u64, hi: u64) -> i32 {
        unsafe { feo_pool_overlaps(*self.data, *self.count, lo, hi) }
    }
    unsafe fn update(&self, lo: u64, hi: u64, touch: bool, remove: bool) -> i32 {
        unsafe {
            feo_pool_update(
                self.data,
                self.count,
                self.capacity,
                lo,
                hi,
                touch.into(),
                remove.into(),
            )
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn addr_meets(lo: u64, hi: u64) -> i32 {
    unsafe { ops().addresses.overlaps(lo, hi) }
}
fn address(mem: Object, size: u64, remove: bool) {
    let lo = mem as u64;
    let hi = lo.wrapping_add(size);
    if remove && (mem.is_null() || hi <= lo) {
        return;
    }
    let _lock = lock(state().mu);
    if unsafe { ops().addresses.update(lo, hi, false, remove) } != 0 {
        bump(state().generation);
    }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_pool_addressed(mem: Object, size: u64) {
    address(mem, size, false);
}
#[unsafe(no_mangle)]
extern "C" fn mtl_pool_unaddress(mem: Object, size: u64) {
    address(mem, size, true);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vtouch_overlaps(lo: u64, hi: u64) -> i32 {
    (hi > lo && unsafe { ops().touches.overlaps(lo, hi) } != 0).into()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn vtouch_add_locked(lo: u64, hi: u64) -> i32 {
    unsafe { ops().touches.update(lo, hi, true, false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn vtouch_drop_range_locked(lo: u64, hi: u64) {
    unsafe {
        ops().touches.update(lo, hi, true, true);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn big_of(addr: u64) -> i32 {
    let s = state();
    unsafe {
        (0..*s.nbig)
            .find(|&i| {
                let b = &*s.big.add(i as usize);
                b.lo <= addr && addr < b.hi
            })
            .unwrap_or(-1)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn big_by_mem(mem: Object) -> i32 {
    let s = state();
    unsafe {
        (0..*s.nbig)
            .find(|&i| (*s.big.add(i as usize)).mem == mem)
            .unwrap_or(-1)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_in_gmem(p: &Pool) -> i32 {
    unsafe { (*ops().raw_table != 0 && p.skip == 0 && addr_meets(p.lo, p.hi) != 0).into() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_vtex_skippable_locked(p: &Pool) -> i32 {
    unsafe {
        if p.reach == SPAN || (p.flags & VIRTUAL == 0 && (p.reach != END || big_of(p.lo) >= 0)) {
            return 0;
        }
        (p.other == 0
            && vrange_overlaps(state().vbuf.table, p.lo, p.hi) == 0
            && vtouch_overlaps(p.lo, p.hi) == 0
            && vrange_covers(state().vtex.table, p.lo, p.hi) != 0)
            .into()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pool_res_note(buf: Object, out: *mut c_char, len: usize) -> i32 {
    if buf.is_null() || out.is_null() || len == 0 {
        return 0;
    }
    unsafe {
        *out = 0;
        let _lock = lock(state().mu);
        for i in 0..*state().count {
            let p = &*slot(i);
            if p.buffer != buf {
                continue;
            }
            let usage = match (pool_in_gmem(p) != 0, p.other != 0, p.texture_reads != 0) {
                (true, true, _) => c"gmem_map+direct",
                (true, false, _) => c"gmem_map-only",
                (false, true, _) => c"direct",
                (false, false, true) => c"tex-upload",
                _ => c"unlooked",
            };
            let span = match p.reach {
                WHOLE => c", whole-big",
                SPAN => c", span",
                _ if p.flags & VIRTUAL != 0 => c", seg",
                _ if p.reach == SHORT || big_of(p.lo) >= 0 => c", chunk",
                _ => c"",
            };
            snprintf(
                out,
                len,
                c" [pool flags %#x, %s, other %u, tex %u%s]".as_ptr(),
                p.flags,
                usage.as_ptr(),
                p.other,
                p.texture_reads,
                span.as_ptr(),
            );
            return 1;
        }
        0
    }
}

unsafe fn add(array: Id, buffer: Id) {
    unsafe {
        send!(array,c"addObject:",Id=>buffer;());
    }
}
unsafe fn count(array: Id) -> usize {
    unsafe { send!(array,c"count";usize) }
}
unsafe fn object(array: Id, index: usize) -> Id {
    unsafe { send!(array,c"objectAtIndex:",usize=>index;Id) }
}

// Transfer the last strong reference from g_keep through the retiring
// array before dropping it. A weak table tracks retired-but-live buffers.
unsafe fn unpin(buffer: Id, gone: Id) {
    unsafe {
        let keep_alive = Owned(objc_retain(buffer));
        send!(*ops().keep,c"removeObject:",Id=>buffer;());
        add(gone, buffer);
        if (*ops().dead).is_null() {
            let table = send!(objc_getClass(c"NSHashTable".as_ptr()),c"weakObjectsHashTable";Id);
            objc_storeStrong(ops().dead, table);
        }
        add(*ops().dead, buffer);
        drop(keep_alive);
    }
}
unsafe fn detach(d: &mut Detach, gone: Id) {
    unsafe {
        loop {
            let raw = feo_pool_detach_next(d);
            if raw.is_null() {
                break;
            }
            unpin(raw.cast_mut(), gone);
        }
    }
}
unsafe fn detach_range(action: i32, lo: u64, hi: u64) {
    let mut d = Detach {
        action,
        lo,
        hi,
        ..Default::default()
    };
    unsafe {
        // Texture insertion usually has nothing to retire.
        let first = feo_pool_detach_next(&mut d);
        if !first.is_null() {
            let gone = new(c"NSMutableArray");
            unpin(first.cast_mut(), gone.0);
            detach(&mut d, gone.0);
            pool_gone_release(gone.0);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn vtex_add(serial: u64, pool: Object, lo: u64, hi: u64) {
    if serial == 0 || hi <= lo {
        return;
    }
    let _pool = Autorelease::new();
    let s = state();
    let _lock = lock(s.mu);
    unsafe {
        if vrange_put(s.vtex.table, serial, pool, lo, hi) != 0 {
            (*s.vtex.mirror).store(*s.vtex.count, Relaxed);
            detach_range(TEXTURE, lo, hi);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn big_retire_chunks_note(buffers: Id) {
    unsafe {
        if count(buffers) == 0 {
            return;
        }
        let o = ops();
        let _lock = lock(o.retire_lock);
        if (*o.retire).is_null() {
            install(o.retire, new(c"NSMutableArray"));
        }
        send!(*o.retire,c"addObjectsFromArray:",Id=>buffers;());
        (*o.retire_count).store(count(*o.retire) as u32, Release);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_gone_release(gone: Id) {
    unsafe {
        // Pair with submission start. Read the open submission's fence
        // first: a commit publishes its new fence before clearing open.
        fence(SeqCst);
        let o = ops();
        let open = (*o.open).load(SeqCst);
        if let Some(between) = *o.between {
            between();
        }
        let retire = if open != 0 {
            open
        } else {
            (*o.committed).load(SeqCst)
        };
        for i in 0..count(gone) {
            (o.defer)(object(gone, i), retire);
        }
    }
}

unsafe fn remove(mem: Object, gone: Id, record: bool) {
    unsafe {
        (ops().drop_pool)(mem);
        let mut d = Detach {
            key: mem,
            record: record.into(),
            ..Default::default()
        };
        detach(&mut d, gone);
        if d.hi > d.lo {
            (ops().drop_range)(d.lo, d.hi);
        }
        if d.ordinary_hi > d.ordinary_lo {
            (ops().drop_range)(d.ordinary_lo, d.ordinary_hi);
            if d.still == 0 {
                vtouch_drop_range_locked(d.ordinary_lo, d.ordinary_hi);
            }
        }
    }
}

fn page_bounds(lo: u64, hi: u64) -> (u64, u64) {
    let mask = unsafe { getpagesize() } as u64 - 1;
    (lo & !mask, hi.wrapping_add(mask) & !mask)
}

#[cold]
unsafe fn allocation_failed(mem: Object, size: u64, base: u64, end: u64) -> ! {
    let mut address = base as usize;
    unsafe {
        while address < end as usize {
            let (mut bytes, mut info, mut count, mut port) = (0, [0; 9], 9, 0);
            let status = vm_region_64(
                mach_task_self_,
                &mut address,
                &mut bytes,
                9,
                info.as_mut_ptr(),
                &mut count,
                &mut port,
            );
            if port != 0 {
                mach_port_deallocate(mach_task_self_, port);
            }
            if status != 0 {
                dm_log(
                    c"[dm] [nvn-mtl] [RED]   no VM region at or after %#llx".as_ptr(),
                    address,
                );
                break;
            }
            dm_log(
                c"[dm] [nvn-mtl] [RED]   VM region %#llx+%#llx protection %d (max %d)".as_ptr(),
                address,
                bytes,
                info[0],
                info[1],
            );
            if bytes == 0 {
                break;
            }
            address = address.saturating_add(bytes);
        }
        fatal!(
            "memory pool %p+%#llx: failed to create the zero-copy buffer over %#lx..%#lx",
            mem,
            size,
            base,
            end
        );
    }
}

unsafe fn make_buffer(mem: Object, size: u64, base: u64, end: u64) -> Owned {
    unsafe {
        let first = Owned((ops().allocate)(base, end));
        if !first.0.is_null() {
            return first;
        }
        // Preserve the bounded backoff when the driver refuses to wire a
        // valid zero-copy buffer under system-wide memory pressure.
        for t in 0..12 {
            usleep(10_000 << t.min(4));
            let buf = Owned((ops().allocate)(base, end));
            if !buf.0.is_null() {
                dm_log(c"[dm] [nvn-mtl] [RED] memory pool %p+%#llx: the zero-copy buffer was refused, created at retry %d".as_ptr(),mem,size,t+1);
                return buf;
            }
        }
        allocation_failed(mem, size, base, end)
    }
}

fn entry(lo: u64, hi: u64, base: u64, key: Object, reach: i32, flags: u32) -> Pool {
    Pool {
        lo,
        hi,
        base,
        buffer: null(),
        gpu: 0,
        key,
        resident: 0,
        born: unsafe { clock_gettime_nsec_np(6) },
        end: hi,
        reach,
        texture_reads: 0,
        other: 0,
        len: 0,
        flags,
        skip: 0,
    }
}

unsafe fn pin(p: &mut Pool, buf: Owned) {
    unsafe {
        add(*ops().keep, buf.0);
        p.buffer = buf.0;
        p.gpu = send!(buf.0,c"gpuAddress";u64);
        p.len = send!(buf.0,c"length";u64);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_materialize(p: &mut Pool) {
    if !p.buffer.is_null() {
        return;
    }
    let (_, end) = page_bounds(p.lo, p.hi);
    unsafe {
        pin(p, make_buffer(p.key, p.hi.wrapping_sub(p.lo), p.base, end));
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_res(i: i32) {
    unsafe {
        let p = slot(i);
        if (*p).resident != 0 {
            return;
        }
        pool_materialize(&mut *p);
        (ops().resident)((*p).buffer.cast_mut());
        (ops().commit)();
        (*p).resident = 1;
        *state().resident += 1;
    }
}

// Every caller holds g_mu. Reallocation invalidates all pointers into
// the old array, so callers keep only indices while publishing entries.
unsafe fn append(p: Pool, indexed: bool) -> i32 {
    let s = state();
    unsafe {
        let n = *s.count;
        if n < 0 {
            fatal!("memory pool table underflow");
        }
        let cap = ops().capacity;
        if n >= *cap {
            *cap = if *cap == 0 {
                64
            } else {
                (*cap)
                    .checked_mul(2)
                    .unwrap_or_else(|| fatal!("memory pool table overflow"))
            };
            let size = *cap as usize * size_of::<Pool>();
            let grown = realloc((*s.pools).cast(), size);
            if grown.is_null() {
                fatal!("no memory for the memory pool table (%zu bytes)", size);
            }
            *s.pools = grown.cast();
        }
        if indexed {
            *s.last = -1;
        } else {
            *s.valid = 0;
        }
        bump(s.generation);
        *s.count = n + 1;
        slot(n).write(p);
        if indexed {
            index_insert(n);
        }
        n
    }
}

struct Registration {
    mem: Object,
    size: u64,
    lo: u64,
    hi: u64,
    base: u64,
    end: u64,
    sparse: bool,
    flags: u32,
}
const BIG_MIN: u64 = 256 << 20;
const BIG_MAX: i32 = 32;
static CHUNK_MODE: AtomicI32 = AtomicI32::new(-1);
static CHUNK_MESSAGES: AtomicU32 = AtomicU32::new(0);
fn chunks_enabled() -> bool {
    let mut mode = CHUNK_MODE.load(Relaxed);
    if mode < 0 {
        let v = unsafe { getenv(c"DM_NVN_POOL_CHUNKS".as_ptr()) };
        mode = (v.is_null() || unsafe { atoi(v) } != 0).into();
        CHUNK_MODE.store(mode, Relaxed);
    }
    mode != 0
}
impl Registration {
    fn prepare(mem: Object, size: u64, sparse: bool, flags: u32) -> Self {
        let lo = mem as u64;
        let hi = lo.wrapping_add(size);
        let (base, end) = page_bounds(lo, hi);
        Self {
            mem,
            size,
            lo,
            hi,
            base,
            end,
            sparse,
            flags,
        }
    }
    unsafe fn publish(&self) {
        let s = state();
        unsafe {
            if !self.sparse && self.size >= BIG_MIN && chunks_enabled() && *s.nbig < BIG_MAX {
                let count = self.end.wrapping_sub(self.base) / STRIDE + 1;
                let chunks = calloc(count as usize, size_of::<i32>()).cast::<i32>();
                if chunks.is_null() {
                    fatal!("pool chunk table");
                }
                s.big.add(*s.nbig as usize).write(Big {
                    lo: self.lo,
                    hi: self.hi,
                    base: self.base,
                    end: self.end,
                    mem: self.mem,
                    chunks,
                    full: 0,
                    has_chunks: 0,
                    flags: self.flags,
                });
                *s.nbig += 1;
                *s.valid = 0;
                *s.last = -1;
                bump(s.generation);
                (*s.large_count).fetch_add(1, SeqCst);
                if CHUNK_MESSAGES.fetch_add(1, Relaxed) < 8 {
                    dm_log(c"[dm] [nvn-mtl] memory pool %p+%llu MB: in chunks, wired as far as lookups reach".as_ptr(),self.mem,self.size>>20);
                }
            } else {
                append(
                    entry(
                        self.lo,
                        self.hi,
                        self.base,
                        self.mem,
                        if self.sparse { SHORT } else { END },
                        self.flags,
                    ),
                    true,
                );
            }
            *ops().adds = (*ops().adds).wrapping_add(1);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_pool_add_flags(mem: Object, size: u64, flags: u32) {
    unsafe {
        mtl_init();
    }
    let registration = Registration::prepare(mem, size, false, flags);
    {
        let _lock = lock(state().mu);
        unsafe {
            registration.publish();
        }
    }
    reg_bump(-1, POOL_CHANGE);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_pool_add(mem: Object, size: u64) {
    unsafe {
        mtl_pool_add_flags(mem, size, 0);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_pool_del(mem: Object) {
    reg_bump(-1, POOL_CHANGE);
    let _pool = Autorelease::new();
    unsafe {
        let gone = new(c"NSMutableArray");
        {
            let _lock = lock(state().mu);
            remove(mem, gone.0, false);
            pool_gone_release(gone.0);
        }
        (ops().drain)();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_pool_replace(
    del: *const Object,
    ndel: i32,
    add: *const Object,
    size: *const u64,
    nadd: i32,
) {
    unsafe {
        mtl_init();
        let mut pending = Vec::new();
        if pending.try_reserve_exact(nadd as usize).is_err() {
            fatal!("pool replacement");
        }
        for i in 0..nadd as usize {
            pending.push(Registration::prepare(
                *add.add(i),
                *size.add(i),
                true,
                VIRTUAL,
            ));
        }
        reg_bump(-1, POOL_CHANGE);
        {
            let _pool = Autorelease::new();
            let gone = new(c"NSMutableArray");
            {
                // Sparse runs replace their predecessors atomically. Replay
                // cannot observe a transient hole during a merge or split.
                let _lock = lock(state().mu);
                for i in 0..ndel {
                    remove(*del.add(i as usize), gone.0, true);
                }
                for registration in &pending {
                    registration.publish();
                }
                pool_gone_release(gone.0);
            }
            (ops().drain)();
        }
        drop(pending);
        reg_bump(-1, POOL_CHANGE);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn big_new(b: *mut Big, lo: u64, hi: u64, end: u64, reach: i32) -> i32 {
    unsafe {
        let buffer = Owned((ops().allocate)(lo, end));
        if buffer.0.is_null() {
            dm_log(c"[dm] [nvn-mtl] [RED] memory pool %p: the zero-copy buffer over %#lx..%#lx was refused".as_ptr(),(*b).mem,lo,end);
            return -1;
        }
        let mut p = entry(
            lo.max((*b).lo),
            hi.min((*b).hi),
            lo,
            (*b).mem,
            reach,
            (*b).flags,
        );
        p.end = end.min((*b).hi);
        pin(&mut p, buffer);
        append(p, false)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn big_take_chunks_locked(b: *mut Big, gone: Id) {
    unsafe {
        let mut d = Detach {
            action: CHUNKS,
            key: (*b).mem,
            ..Default::default()
        };
        detach(&mut d, gone);
        let count = (*b).end.wrapping_sub((*b).base) / STRIDE + 1;
        (*b).chunks.write_bytes(0, count as usize);
        if (*b).has_chunks != 0 {
            (*b).has_chunks = 0;
            (*state().chunked).fetch_sub(1, Relaxed);
        }
    }
}
static PROMOTION_MESSAGES: AtomicU32 = AtomicU32::new(0);
#[unsafe(no_mangle)]
unsafe extern "C" fn big_full_locked(b: *mut Big, why: Text) -> i32 {
    unsafe {
        let n = big_new(b, (*b).base, (*b).end, (*b).end, WHOLE);
        if n < 0 {
            return -1;
        }
        (*b).full = n + 1;
        let gone = new(c"NSMutableArray");
        big_take_chunks_locked(b, gone.0);
        let n = count(gone.0);
        if n != 0 {
            big_retire_chunks_note(gone.0);
            pool_gone_release(gone.0);
        }
        if PROMOTION_MESSAGES.fetch_add(1, Relaxed) < 16 {
            let mut retired = 0u64;
            for i in 0..n {
                retired = retired.wrapping_add(send!(object(gone.0,i),c"length";u64));
            }
            let reason = if why.is_null() {
                c"unknown length".as_ptr()
            } else {
                why
            };
            let action = if n != 0 { c"defer-retiring" } else { c"no" };
            dm_log(c"[dm] [nvn-mtl] memory pool %p+%llu MB: one buffer of the whole pool (%s); %s %lu prior chunks (%llu MB)".as_ptr(),(*b).mem,(*b).hi.wrapping_sub((*b).lo)>>20,reason,action.as_ptr(),n,retired>>20);
        }
        // Chunk removal can swap the full entry into a vacated slot.
        (*b).full - 1
    }
}
unsafe fn make_chunk(b: *mut Big, lo: u64, end: u64, old: i32) -> i32 {
    unsafe {
        let k = lo.wrapping_sub((*b).base) / STRIDE;
        let reach = if end >= (*b).end { END } else { SHORT };
        let mut id = big_new(b, lo, lo.wrapping_add(STRIDE), end, reach);
        if id < 0 {
            return -1;
        }
        if old >= 0 {
            let buffer = (*slot(old)).buffer;
            let gone = new(c"NSMutableArray");
            if !buffer.is_null() {
                unpin(buffer.cast_mut(), gone.0);
            }
            if (*slot(old)).resident != 0 {
                *state().resident -= 1;
            }
            ptr::copy_nonoverlapping(slot(id), slot(old), 1);
            *state().count -= 1;
            id = old;
            if !buffer.is_null() {
                big_retire_chunks_note(gone.0);
                pool_gone_release(gone.0);
            }
        }
        *(*b).chunks.add(k as usize) = id + 1;
        if (*b).has_chunks == 0 {
            (*b).has_chunks = 1;
            (*state().chunked).fetch_add(1, Relaxed);
        }
        id
    }
}
unsafe fn make_span(lo: u64, hi: u64) -> i32 {
    let s = state();
    unsafe {
        if *s.spans != 0 {
            for i in 0..*s.count {
                let p = &*slot(i);
                if p.reach == SPAN && p.lo <= lo && p.hi >= hi {
                    return i;
                }
            }
        }
        let (base, end) = page_bounds(lo, hi);
        let buffer = make_buffer(lo as Object, hi.wrapping_sub(lo), base, end);
        {
            let _pool = Autorelease::new();
            detach_range(SUBSUMED, lo, hi);
        }
        let mut p = entry(lo, hi, base, null(), SPAN, VIRTUAL);
        pin(&mut p, buffer);
        *s.spans += 1;
        append(p, false)
    }
}

struct Bounds {
    lo: u64,
    hi: u64,
    reach: i32,
    whole: i32,
    promote: Object,
}
impl Bounds {
    fn new() -> Self {
        Self {
            lo: 0,
            hi: 0,
            reach: -1,
            whole: -1,
            promote: null(),
        }
    }
}

unsafe fn resolve(
    addr: u64,
    len: u64,
    why: Text,
    can_promote: bool,
    mut bounds: Option<&mut Bounds>,
) -> i32 {
    let mut p = Plan::default();
    unsafe {
        let i = match feo_span_resolve(addr, len, &mut p) {
            MAKE_FULL => {
                if can_promote
                    && (*p.big).has_chunks != 0
                    && (ops().can_drain)() != 0
                    && let Some(out) = bounds.as_mut()
                {
                    out.promote = (*p.big).mem;
                    return MAKE_FULL;
                }
                return big_full_locked(p.big, why);
            }
            MAKE_CHUNK => make_chunk(p.big, p.lo, p.end, p.old),
            MAKE_SPAN => make_span(p.lo, p.hi),
            i => i,
        };
        if i >= 0
            && p.cache != 0
            && let Some(out) = bounds
        {
            feo_span_cache(
                &p,
                i,
                &mut out.lo,
                &mut out.hi,
                &mut out.reach,
                &mut out.whole,
            );
        }
        i
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_find(addr: u64, len: u64) -> i32 {
    unsafe { resolve(addr, len, null(), false, None) }
}

#[derive(Clone, Copy)]
struct ResultSlots {
    buffer: *mut Id,
    offset: *mut u64,
    gpu: *mut u64,
    size: *mut u64,
    whole: *mut i32,
}
impl ResultSlots {
    #[inline]
    unsafe fn publish(self, e: &Entry, addr: u64, whole: i32) {
        let offset = addr.wrapping_sub(e.base);
        unsafe {
            *self.buffer = e.buffer.cast_mut();
            *self.offset = offset;
            if !self.gpu.is_null() {
                *self.gpu = e.gpu.wrapping_add(offset);
            }
            if !self.size.is_null() {
                *self.size = e.len;
            }
            if !self.whole.is_null() {
                *self.whole = whole;
            }
        }
    }
}

unsafe fn note_lookup(id: i32) {
    unsafe {
        let p = slot(id);
        if (ops().upload)() != 0 {
            (*p).texture_reads = (*p).texture_reads.wrapping_add(1);
        } else {
            (*p).other = (*p).other.wrapping_add(1);
            if (*p).skip != 0 {
                (*p).skip = 0;
                bump(state().generation);
            }
            if (*p).reach == SPAN {
                let (lo, hi) = ((*p).lo, (*p).hi);
                vtouch_add_locked(lo, hi);
                if feo_vseg_clear_skip(lo, hi, 0) != 0 {
                    bump(state().generation);
                }
            }
        }
        let reclaim = (*p).resident == 0 && (*p).reach == SPAN;
        pool_res(id);
        if reclaim {
            let _pool = Autorelease::new();
            detach_range(COVERED, (*p).lo, (*p).hi);
        }
    }
}

#[inline(never)]
unsafe fn miss(addr: u64, len: u64, why: Text, out: ResultSlots) -> i32 {
    unsafe {
        let s = state();
        for pass in 0..2 {
            let mut bounds = Bounds::new();
            let guard = lock(s.mu);
            let i = resolve(addr, len, why, pass == 0, Some(&mut bounds));
            if i == MAKE_FULL && !bounds.promote.is_null() {
                // Draining can re-enter the pool table. Retry once under
                // the lock with in-place promotion as the fallback.
                drop(guard);
                (ops().promote)(bounds.promote, why);
                continue;
            }
            if i < 0 {
                return 0;
            }
            note_lookup(i);
            let p = &*slot(i);
            let whole = if bounds.whole >= 0 {
                bounds.whole
            } else {
                ordinary(p)
            };
            let entry = Entry::capture(p, &bounds, whole);
            (*cache(replay())).put((*s.generation).load(Relaxed), addr, entry);
            out.publish(&entry, addr, whole);
            return 1;
        }
    }
    0
}
#[inline]
unsafe fn lookup(addr: u64, len: u64, why: Text, out: ResultSlots) -> i32 {
    unsafe {
        if let Some(entry) = pc_get(addr, len).as_ref() {
            out.publish(entry, addr, i32::from(entry.whole));
            1
        } else {
            miss(addr, len, why, out)
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_lookup_why_ex(
    addr: u64,
    len: u64,
    why: Text,
    buffer: *mut Id,
    offset: *mut u64,
    gpu: *mut u64,
    size: *mut u64,
    whole: *mut i32,
) -> i32 {
    unsafe {
        lookup(
            addr,
            len,
            why,
            ResultSlots {
                buffer,
                offset,
                gpu,
                size,
                whole,
            },
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_addr(addr: u64, len: u64, buffer: *mut Id, offset: *mut u64) -> i32 {
    unsafe {
        lookup(
            addr,
            len,
            null(),
            ResultSlots {
                buffer,
                offset,
                gpu: null_mut(),
                size: null_mut(),
                whole: null_mut(),
            },
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_addr(
    addr: u64,
    len: u64,
    buffer: *mut Id,
    offset: *mut u64,
    gpu: *mut u64,
) -> i32 {
    unsafe {
        lookup(
            addr,
            len,
            null(),
            ResultSlots {
                buffer,
                offset,
                gpu,
                size: null_mut(),
                whole: null_mut(),
            },
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_addr_why(
    addr: u64,
    len: u64,
    buffer: *mut Id,
    offset: *mut u64,
    gpu: *mut u64,
    why: Text,
) -> i32 {
    unsafe {
        lookup(
            addr,
            len,
            why,
            ResultSlots {
                buffer,
                offset,
                gpu,
                size: null_mut(),
                whole: null_mut(),
            },
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_addr_len(
    addr: u64,
    len: u64,
    buffer: *mut Id,
    offset: *mut u64,
    gpu: *mut u64,
    size: *mut u64,
) -> i32 {
    unsafe {
        lookup(
            addr,
            len,
            null(),
            ResultSlots {
                buffer,
                offset,
                gpu,
                size,
                whole: null_mut(),
            },
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_addr_len_why(
    addr: u64,
    len: u64,
    buffer: *mut Id,
    offset: *mut u64,
    gpu: *mut u64,
    size: *mut u64,
    why: Text,
) -> i32 {
    unsafe {
        lookup(
            addr,
            len,
            why,
            ResultSlots {
                buffer,
                offset,
                gpu,
                size,
                whole: null_mut(),
            },
        )
    }
}
