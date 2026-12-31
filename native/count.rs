// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mac HLE coverage. The loader registers calls before starting a guest.
//! Stubs live for the process lifetime, as do their counter addresses.
use std::{
    collections::HashMap,
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::File,
    io::{self, BufWriter, Write},
    os::unix::ffi::OsStrExt,
    ptr,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
};

type Ptr = *mut c_void;
type Text = *const c_char;
const CAPACITY: usize = 8192;
const MAP_PRIVATE_ANON: i32 = 0x1002;
const RW: i32 = 3;
const RX: i32 = 5;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn mprotect(base: Ptr, len: usize, prot: i32) -> i32;
    fn sys_icache_invalidate(base: Ptr, len: usize);
    fn atexit(handler: extern "C" fn()) -> i32;
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static SVC: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];
static COUNTS: [AtomicU64; CAPACITY] = [const { AtomicU64::new(0) }; CAPACITY];
static TEMPLATE: LazyLock<Option<std::ffi::OsString>> = LazyLock::new(|| {
    let path = std::env::var_os("DM_HLECOUNT");
    ENABLED.store(path.is_some(), Relaxed);
    path
});

// Process IDs can vary after fork. Interpret only the documented %d and
// an escaped percent. Never hand an environment string to printf.
fn report_name(template: &OsStr) -> CString {
    let mut path = Vec::new();
    let mut bytes = template.as_bytes().iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        if byte == b'%' && bytes.next_if_eq(&b'd').is_some() {
            path.extend_from_slice(std::process::id().to_string().as_bytes());
        } else {
            if byte == b'%' {
                bytes.next_if_eq(&b'%');
            }
            path.push(byte);
        }
    }
    path.truncate(1023);
    CString::new(path).expect("environment values cannot contain nul")
}

// Preserve the complete AArch64 calling convention by using only the two
// intra-procedure scratch registers. The counter stays in writable data
// after the code page becomes executable.
#[repr(C)]
struct Stub {
    words: [u32; 6],
    counter: *const AtomicU64,
    target: Ptr,
    reserved: u64,
}
const _: () = assert!(size_of::<Stub>() == 48 && align_of::<Stub>() == 8);
const BYTES: usize = size_of::<Stub>() * CAPACITY;

struct Entry {
    kind: Box<[u8]>,
    name: Box<[u8]>,
}

struct Registry {
    base: *mut Stub,
    entries: Vec<Entry>,
    by_function: HashMap<usize, Vec<usize>>,
    sealed: bool,
    warned: bool,
}

// SAFETY: base is a dedicated mapping. Only the lock holder can write the
// stubs, and never once sealed. Guest calls touch only static atomic data.
unsafe impl Send for Registry {}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

impl Registry {
    fn new() -> Self {
        // SAFETY: anonymous, page-aligned, initially writable and non-executable.
        let page = unsafe { mmap(ptr::null_mut(), BYTES, RW, MAP_PRIVATE_ANON, -1, 0) };
        if page.addr() == usize::MAX {
            unsafe { dm_log(c"[dm] FATAL DM_HLECOUNT mmap".as_ptr()) };
            std::process::abort();
        }
        unsafe { atexit(hlecount_flush) };
        Self {
            base: page.cast(),
            entries: Vec::new(),
            by_function: HashMap::new(),
            sealed: false,
            warned: false,
        }
    }

    fn register(&mut self, kind: &CStr, name: &CStr, target: Ptr) -> Ptr {
        if self.sealed {
            if !self.warned {
                self.warned = true;
                unsafe {
                    dm_log(c"[dm] [RED] DM_HLECOUNT: resolution after the pages were sealed (%s), later entries are not counted".as_ptr(), name.as_ptr());
                }
            }
            return target;
        }
        let indices = self.by_function.entry(target.addr()).or_default();
        for &index in &*indices {
            if self.entries[index].name.as_ref() == name.to_bytes() {
                return self.base.wrapping_add(index).cast();
            }
        }
        let index = self.entries.len();
        if index == CAPACITY {
            unsafe {
                dm_log(
                    c"[dm] FATAL DM_HLECOUNT more than %d entries".as_ptr(),
                    CAPACITY as i32,
                )
            };
            std::process::abort();
        }
        indices.push(index);
        self.entries.push(Entry {
            kind: kind.to_bytes().into(),
            name: name.to_bytes().into(),
        });
        // SAFETY: index names the next unused 48-byte slot of the RW mapping.
        unsafe {
            let slot = self.base.add(index);
            slot.write(Stub {
                words: [
                    0x5800_00d0, // ldr x16, counter
                    0xd280_0031, // mov x17, #1
                    0xf831_021f, // stadd x17, [x16]
                    0x5800_00b0, // ldr x16, target
                    0xd61f_0200, // br x16
                    0xd503_201f, // nop
                ],
                counter: &COUNTS[index],
                target,
                reserved: 0,
            });
            slot.cast()
        }
    }

    fn write(&self, path: &CStr) -> io::Result<()> {
        let mut out = BufWriter::new(File::create(OsStr::from_bytes(path.to_bytes()))?);
        out.write_all(b"kind\tname\tcount\n")?;
        for (entry, count) in self.entries.iter().zip(&COUNTS) {
            out.write_all(&entry.kind)?;
            out.write_all(b"\t")?;
            out.write_all(&entry.name)?;
            writeln!(out, "\t{}", count.load(Relaxed))?;
        }
        for (num, count) in SVC.iter().enumerate() {
            let n = count.load(Relaxed);
            if n > 0 {
                // C %#x emits no prefix for zero.
                let prefix = if num == 0 { "" } else { "0x" };
                writeln!(out, "SVC\t{prefix}{num:x}\t{n}")?;
            }
        }
        out.flush()
    }
}

// SAFETY: The loader provides terminated kind and name strings and a target
// valid for the process lifetime. Only enter the returned code after sealing.
#[unsafe(no_mangle)]
unsafe extern "C" fn hlecount_wrap(kind: Text, name: Text, target: Ptr) -> Ptr {
    if TEMPLATE.is_none() || target.is_null() || kind.is_null() || name.is_null() {
        return target;
    }
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let state = registry.get_or_insert_with(Registry::new);
    unsafe { state.register(CStr::from_ptr(kind), CStr::from_ptr(name), target) }
}

#[unsafe(no_mangle)]
extern "C" fn hlecount_seal() {
    if TEMPLATE.is_none() {
        return;
    }
    let registry = &mut *REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = registry else { return };
    let base = state.base.cast();
    // SAFETY: the whole mapping was created here. The lock excludes writers
    // during the permission transition and all later registrations bypass it.
    unsafe {
        if mprotect(base, BYTES, RX) != 0 {
            dm_log(c"[dm] FATAL DM_HLECOUNT mprotect".as_ptr());
            std::process::abort();
        }
        state.sealed = true;
        sys_icache_invalidate(base, BYTES);
        dm_log(
            c"[dm] DM_HLECOUNT: %u counting stubs sealed".as_ptr(),
            state.entries.len() as u32,
        );
    }
}

#[unsafe(no_mangle)]
extern "C" fn hlecount_svc(num: i32) {
    // Stay on the fast path for disabled diagnostics. As in hle_count.c, the
    // SVC dispatcher does not itself initialize the environment setting.
    if ENABLED.load(Relaxed)
        && let Some(count) = SVC.get(num as usize)
    {
        count.fetch_add(1, Relaxed);
    }
}

#[unsafe(no_mangle)]
extern "C" fn hlecount_flush() {
    let Some(template) = TEMPLATE.as_ref() else {
        return;
    };
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = registry.as_ref() else {
        return;
    };
    let path = report_name(template);
    let ok = state.write(&path).is_ok();
    unsafe {
        if ok {
            dm_log(
                c"[dm] DM_HLECOUNT: %u entries → %s".as_ptr(),
                state.entries.len() as u32,
                path.as_ptr(),
            );
        } else {
            dm_log(
                c"[dm] [RED] DM_HLECOUNT cannot write %s".as_ptr(),
                path.as_ptr(),
            );
        }
    }
}
