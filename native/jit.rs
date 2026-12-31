// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! In-process nn::jit service. The loader owns the plugin's lifetime and
//! reserved image layout. Only the four direct calls can enter a plugin.
use crate::force::{Entry, service};
use core::{
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of, transmute},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};
use std::{
    collections::HashMap,
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

type Ptr = *mut c_void;
type Input = *const c_void;
type Text = *const c_char;
type Digest = [u8; 32];
const INPUT_LIMIT: usize = 1 << 20;
const ANON_PRIVATE: i32 = 0x1002;
const FIXED: i32 = 0x10;
const MAP_JIT: i32 = 0x800;
const RW: i32 = 3;
const EXEC: i32 = 4;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Range {
    offset: usize,
    size: usize,
}

impl Range {
    fn fits(self, size: usize) -> bool {
        self.offset <= size && self.size <= size - self.offset
    }
    fn contains(self, address: usize) -> bool {
        address >= self.offset && address - self.offset < self.size
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    rx: Range,
    ro: Range,
}

#[repr(C)]
struct Config {
    user: Info,
    transfer: Range,
    system: Info,
}

// Projection of dm.h's stable module table. Do not borrow a whole record
// while another loader thread can change its activation state.
#[repr(C)]
struct Module {
    name: [c_char; 16],
    _dir: MaybeUninit<usize>,
    base: usize,
    size: usize,
    _layout: MaybeUninit<[u8; 2232]>,
    patch_off: i64,
    _symbols: MaybeUninit<[u8; 144]>,
    init: usize,
    _arrays: MaybeUninit<[u8; 16]>,
    fini: usize,
    _runtime: MaybeUninit<[u8; 160]>,
}

type Control = unsafe extern "C" fn(*mut i32, *mut Config, u64, Input, usize, Ptr, usize) -> u64;
type Generate = unsafe extern "C" fn(
    *mut i32,
    *mut Range,
    *mut Range,
    *mut Config,
    u64,
    Input,
    usize,
    *const Range,
    *const Range,
    Input,
    usize,
    Ptr,
    usize,
) -> u64;

struct Plugin {
    module: *mut Module,
    generate: Generate,
    control: Option<Control>,
}

#[derive(Default, Clone, Copy)]
struct Stats {
    calls: u64,
    bytes: usize,
    ns: u64,
}

// The SDK copies bytes 8..40 directly. The plugin can retain the address
// passed to OnPrepared. Allocate the handle once, before that callback.
#[repr(C)]
struct Environment {
    service: usize,
    info: Info,
    config: UnsafeCell<Config>,
    plugin: Option<Plugin>,
    session: Mutex<[Stats; 8]>,
    run: u64,
}

const _: () = {
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, base) == 24 && offset_of!(Module, size) == 32);
    assert!(offset_of!(Module, patch_off) == 2272);
    assert!(offset_of!(Module, init) == 2424 && offset_of!(Module, fini) == 2448);
    assert!(size_of::<Range>() == 16 && size_of::<Info>() == 32);
    assert!(size_of::<Config>() == 80 && offset_of!(Config, system) == 48);
    assert!(offset_of!(Environment, info) == 8 && offset_of!(Environment, config) == 40);
};

unsafe extern "C" {
    static mut g_mod: *mut Module;
    static mut g_nmod: i32;
    fn module_of(address: Input) -> Ptr;
    fn module_sym(module: Ptr, name: Text) -> Ptr;
    fn nro_find(id: *const u8) -> Ptr;
    fn nro_load_alone(module: *mut Module);
    fn nro_unload_alone(module: *mut Module);
    fn dm_guest_as_contains(address: usize) -> i32;
    fn dm_jit_layout_base() -> Ptr;
    fn dm_jit_serve_dir() -> Text;
    fn dm_log(format: Text, ...);
    fn now_ns() -> u64;
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn CC_SHA256(input: Input, size: u32, hash: *mut u8) -> *mut u8;
    fn memcpy(dest: Ptr, src: Input, size: usize) -> Ptr;
    fn memmove(dest: Ptr, src: Input, size: usize) -> Ptr;
    fn memset(dest: Ptr, value: i32, size: usize) -> Ptr;
    fn arc4random_buf(buf: Ptr, len: usize);
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn mprotect(base: Ptr, len: usize, prot: i32) -> i32;
    fn munmap(base: Ptr, len: usize) -> i32;
    fn pthread_jit_write_protect_np(enabled: i32);
    fn sys_icache_invalidate(base: Ptr, len: usize);
}

macro_rules! log {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {{
        unsafe { dm_log(concat!("[dm] ", $fmt, "\0").as_ptr().cast() $(, $arg)*) }
    }};
}
macro_rules! fatal {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {{
        unsafe { dm_log(concat!("[dm] FATAL ", $fmt, "\0").as_ptr().cast() $(, $arg)*) };
        std::process::abort()
    }};
}

fn should_log(k: u64) -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    k <= 16
        || k.is_power_of_two()
        || *ALL.get_or_init(|| unsafe {
            let value = getenv(c"DM_JIT_LOG".as_ptr());
            !value.is_null() && atoi(value) != 0
        })
}

fn label(text: Text, fallback: &CStr) -> Text {
    if text.is_null() {
        fallback.as_ptr()
    } else {
        text
    }
}

unsafe extern "C" fn plugin_panic(message: Text) {
    log!(
        "[RED] JIT plugin PanicForPlugin: %s",
        label(message, c"(null)")
    );
    fatal!("JIT plugin panic")
}
unsafe extern "C" fn plugin_abort(cond: Text, function: Text, file: Text, line: i32) {
    log!(
        "[RED] JIT plugin abort: %s in %s (%s:%d)",
        label(cond, c""),
        label(function, c""),
        label(file, c""),
        line
    );
    fatal!("JIT plugin abort")
}
unsafe extern "C" fn unexpected(function: Text, file: Text, line: i32) {
    log!(
        "[RED] JIT plugin unexpected default: %s (%s:%d)",
        label(function, c""),
        label(file, c""),
        line
    );
    fatal!("JIT plugin abort")
}
unsafe extern "C" fn resolve(name: Text) -> Ptr {
    match unsafe { CStr::from_ptr(label(name, c"(null)")) }.to_bytes() {
        b"memcpy" => memcpy as Ptr,
        b"memmove" => memmove as Ptr,
        b"memset" => memset as Ptr,
        b"PanicForPlugin" => plugin_panic as Ptr,
        b"_ZN2nn4diag6detail9AbortImplEPKcS3_S3_i" => plugin_abort as Ptr,
        b"_ZN2nn6detail21UnexpectedDefaultImplEPKcS2_i" => unexpected as Ptr,
        _ => {
            log!(
                "[RED] JIT plugin asks for %s, which the host does not provide",
                label(name, c"(null)")
            );
            ptr::null_mut()
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        result.push(DIGITS[(b >> 4) as usize] as char);
        result.push(DIGITS[(b & 15) as usize] as char);
    }
    result
}

unsafe fn sha(input: Input, size: u32) -> Digest {
    let mut hash = [0; 32];
    unsafe { CC_SHA256(input, size, hash.as_mut_ptr()) };
    hash
}

// Both loader buffers belong to the caller. Either can be the NRO.
// Bound the header's file size by the available bytes before hashing.
unsafe fn find_plugin(buffers: &[usize; 5]) -> (*mut Module, CString, u32) {
    for pair in buffers[..4].as_chunks::<2>().0.iter().rev() {
        let image = pair[0] as *const u8;
        if image.is_null()
            || pair[1] < 0x80
            || unsafe { image.add(16).cast::<[u8; 4]>().read() } != *b"NRO0"
        {
            continue;
        }
        let size = unsafe { image.add(24).cast::<u32>().read_unaligned() };
        let size = pair[1].min(size as usize) as u32;
        let hash = unsafe { sha(image.cast(), size) };
        let module = unsafe { nro_find(hash.as_ptr()) }.cast::<Module>();
        let prefix = CString::new(hex(&hash[..8])).unwrap();
        if module.is_null() {
            fatal!(
                "jit::CreateJitEnvironment: no rewritten NRO with SHA-256 %s… (%u bytes): the plugin is not in the patched modules' nro.tsv",
                prefix.as_ptr(),
                size
            );
        }
        return (module, prefix, size);
    }
    fatal!("jit::CreateJitEnvironment: no NRO among the plugin buffers")
}

unsafe fn callback(module: *mut Module, offset: usize) {
    if offset != 0 {
        let address = unsafe { (*module).base }.wrapping_add(offset);
        unsafe { transmute::<usize, unsafe extern "C" fn()>(address)() };
    }
}

unsafe fn prepare(module: *mut Module, config: *mut Config) -> Plugin {
    // SAFETY: The loader resolves these symbols only in the selected
    // module. Each exported function follows the version-one plugin ABI.
    unsafe { nro_load_alone(module) };
    let symbol = |s: &CStr| unsafe { module_sym(module.cast(), s.as_ptr()) };
    let version = symbol(c"nnjitpluginGetVersion");
    let basic = symbol(c"nnjitpluginResolveBasicSymbols");
    let diagnostics = symbol(c"nnjitpluginSetupDiagnostics");
    let configure = symbol(c"nnjitpluginConfigure");
    let prepared = symbol(c"nnjitpluginOnPrepared");
    let generate = symbol(c"nnjitpluginGenerateCode");
    let control = symbol(c"nnjitpluginControl");
    let name = unsafe { (*module).name.as_ptr() };
    if version.is_null() || configure.is_null() || generate.is_null() || prepared.is_null() {
        fatal!(
            "jit: %s lacks the plugin entry points (GetVersion, Configure, GenerateCode, OnPrepared)",
            name
        );
    }
    unsafe { callback(module, (*module).init) };
    let v = unsafe { transmute::<Ptr, unsafe extern "C" fn() -> u64>(version)() };
    if v != 1 {
        fatal!(
            "jit: %s is plugin version %llu, the service takes 1",
            name,
            v
        );
    }
    unsafe {
        if !basic.is_null() {
            transmute::<Ptr, unsafe extern "C" fn(Ptr)>(basic)(resolve as Ptr);
        }
        if !diagnostics.is_null() {
            let mut resolver = resolve as Ptr;
            transmute::<Ptr, unsafe extern "C" fn(u32, *mut Ptr)>(diagnostics)(0, &mut resolver);
        }
        transmute::<Ptr, unsafe extern "C" fn(*mut u32)>(configure)(&mut 0);
        transmute::<Ptr, unsafe extern "C" fn(*mut Config)>(prepared)(config);
        Plugin {
            module,
            generate: transmute::<Ptr, Generate>(generate),
            control: transmute::<Ptr, Option<Control>>(control),
        }
    }
}

// Snapshot the last published environment's ranges for the capture mask.
// No request borrows another handle through a global raw pointer.
type Layout = (usize, Info, Range);
static CURRENT: Mutex<Option<Layout>> = Mutex::new(None);
static IMAGE: OnceLock<Image> = OnceLock::new();

extern "C" fn initialize() -> u32 {
    log!("init takeover: jit::Initialize (in-process service)");
    0
}
extern "C" fn finalize() {}

unsafe extern "C" fn create(
    out: *mut *mut Environment,
    sizes: *const [usize; 2],
    buffers: *const [usize; 5],
    work: *mut u8,
    work_size: usize,
) -> u32 {
    let [rx_size, ro_size] = unsafe { sizes.read() };
    let buffers = unsafe { buffers.read() };
    let transfer_size = buffers[4];
    if (work.addr() | rx_size | ro_size | transfer_size) & 0x1f_ffff != 0
        || rx_size
            .checked_add(ro_size)
            .and_then(|n| n.checked_add(transfer_size))
            .is_none_or(|n| n > work_size)
    {
        fatal!(
            "jit::CreateJitEnvironment: sizes %#llx / %#llx / %#llx, work %p + %#llx (the SDK aborts)",
            rx_size,
            ro_size,
            transfer_size,
            work,
            work_size
        );
    }
    let serve = unsafe { dm_jit_serve_dir() };
    let mut run = 0u64;
    let mut source = None;
    let rx = if serve.is_null() {
        source = Some(unsafe { find_plugin(&buffers) });
        unsafe { arc4random_buf((&raw mut run).cast(), 8) };
        let p = unsafe {
            mmap(
                ptr::null_mut(),
                rx_size,
                RW | EXEC,
                ANON_PRIVATE | MAP_JIT,
                -1,
                0,
            )
        };
        if p.addr() == usize::MAX {
            fatal!("jit: MAP_JIT mapping of %#llx bytes failed", rx_size);
        }
        p
    } else {
        let dir = unsafe { CStr::from_ptr(serve) };
        let image = IMAGE.get_or_init(|| Image::load(dir));
        let base = unsafe { dm_jit_layout_base() };
        if base.is_null() || image.layout[..2] != [rx_size, ro_size] {
            fatal!(
                "jit: the game asks for %#llx bytes of code memory and %#llx of data memory, the image was built for %#llx / %#llx",
                rx_size,
                ro_size,
                image.layout[0],
                image.layout[1]
            );
        }
        unsafe { image.map(base, dir) };
        base
    };
    let ro = unsafe { mmap(ptr::null_mut(), ro_size, RW, ANON_PRIVATE, -1, 0) };
    if ro.addr() == usize::MAX {
        fatal!("jit: data memory of %#llx bytes", ro_size);
    }
    let info = Info {
        rx: Range {
            offset: rx as usize,
            size: rx_size,
        },
        ro: Range {
            offset: ro as usize,
            size: ro_size,
        },
    };
    let transfer = Range {
        offset: work.wrapping_add(rx_size + ro_size) as usize,
        size: transfer_size,
    };
    let env = Box::into_raw(Box::new(Environment {
        service: 0,
        info,
        config: UnsafeCell::new(Config {
            user: info,
            transfer,
            system: info,
        }),
        plugin: None,
        session: Mutex::new([Stats::default(); 8]),
        run,
    }));
    let config = unsafe { (*env).config.get() };
    if let Some((module, prefix, size)) = source {
        unsafe { (*env).plugin = Some(prepare(module, config)) };
        log!(
            "jit::CreateJitEnvironment: plugin %s (SHA-256 %s…, %u bytes) loaded; code memory %p + %#llx (MAP_JIT), data memory %p + %#llx, plugin state %p + %#llx (the work buffer's last part)",
            (*module).name.as_ptr(),
            prefix.as_ptr(),
            size,
            rx,
            rx_size,
            ro,
            ro_size,
            (*config).transfer.offset as Ptr,
            transfer_size
        );
    } else {
        log!(
            "jit::CreateJitEnvironment: served from %s: code memory %p + %#llx (the image's first %#llx bytes), data memory %p + %#llx",
            serve,
            rx,
            rx_size,
            IMAGE.get().unwrap().layout[2],
            ro,
            ro_size
        );
    }
    *CURRENT.lock().unwrap() = Some((env.addr(), info, unsafe { (*config).transfer }));
    unsafe { out.write(env) };
    0
}

unsafe extern "C" fn destroy(handle: *mut Environment) {
    if handle.is_null() {
        return;
    }
    // SAFETY: Destroy ends the SDK handle's lifetime after all calls return.
    let env = unsafe { Box::from_raw(handle) };
    let calls = env.session.lock().unwrap().map(|stats| stats.calls);
    log!(
        "jit::DestroyJitEnvironment: GenerateCode %llu / %llu / %llu / %llu calls (commands 1-4)",
        calls[1],
        calls[2],
        calls[3],
        calls[4]
    );
    if let Some(plugin) = &env.plugin {
        unsafe {
            callback(plugin.module, (*plugin.module).fini);
            nro_unload_alone(plugin.module);
            munmap(env.info.rx.offset as Ptr, env.info.rx.size);
        }
    }
    // The loader keeps served code in its reserved layout.
    unsafe { munmap(env.info.ro.offset as Ptr, env.info.ro.size) };
    let mut current = CURRENT.lock().unwrap();
    if current.is_some_and(|(id, _, _)| id == handle.addr()) {
        *current = None;
    }
}

unsafe extern "C" fn get_info(handle: *const Environment) -> Info {
    unsafe { (*handle).info }
}

unsafe extern "C" fn control(
    handle: *mut Environment,
    cmd: u64,
    input: Input,
    size: usize,
    out: Ptr,
    capacity: usize,
) -> i32 {
    let env = unsafe { &*handle };
    let Some(plugin) = &env.plugin else {
        log!(
            "jit::Control command %llu: served (the plugin does not run; its state is in the image)",
            cmd
        );
        return 0;
    };
    let Some(call) = plugin.control else {
        fatal!("jit::Control: the plugin has no nnjitpluginControl");
    };
    let mut ret = -1;
    let guard = env.session.lock().unwrap();
    let status = unsafe { call(&mut ret, env.config.get(), cmd, input, size, out, capacity) };
    drop(guard);
    let suffix = if status == 0 {
        c""
    } else {
        c" (the plugin's wrapper failed)"
    };
    log!(
        "jit::Control command %llu, in %p + %#zx, out %p + %#zx: %d%s",
        cmd,
        input,
        size,
        out,
        capacity,
        ret,
        suffix.as_ptr()
    );
    if status != 0 {
        fatal!("jit::Control: the plugin's wrapper failed (the SDK aborts)");
    }
    ret
}

struct Request {
    command: u64,
    input: Input,
    input_size: usize,
    code: Range,
    data: Digest,
    data_size: usize,
    output: Ptr,
    capacity: usize,
}

#[derive(Default)]
struct Reply {
    code: Range,
    data: Range,
    result: i32,
}

impl Request {
    // Bulk initialization requests include unstable host addresses. The
    // format identifies them by their length, and hashes small inputs whole.
    unsafe fn input_id(&self) -> Digest {
        if self.input_size <= INPUT_LIMIT {
            unsafe { sha(self.input, self.input_size as u32) }
        } else {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&self.input_size.to_le_bytes());
            id
        }
    }

    fn masked(&self) -> Digest {
        let current = *CURRENT.lock().unwrap();
        let input = Range {
            offset: self.input.addr(),
            size: self.input_size,
        };
        let mut bytes = self.data;
        for (index, word) in bytes.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            let v = usize::from_le_bytes(*word);
            if index * 8 >= self.data_size {
                *word = [0; 8];
            } else if v == self.code.offset
                || (!self.input.is_null() && input.contains(v))
                || current.is_some_and(|(_, info, transfer)| {
                    info.rx.contains(v) || info.ro.contains(v) || transfer.contains(v)
                })
                || unsafe { !module_of(v as Input).is_null() || dm_guest_as_contains(v) != 0 }
            {
                *word = [0xff; 8];
            }
        }
        bytes
    }

    fn key(&self, masked: &Digest, id: &Digest) -> CString {
        let mut record = [0; 80];
        record[..8].copy_from_slice(&self.command.to_le_bytes());
        record[8..16].copy_from_slice(&self.data_size.to_le_bytes());
        record[16..48].copy_from_slice(masked);
        record[48..].copy_from_slice(id);
        let hash = unsafe { sha(record.as_ptr().cast(), record.len() as u32) };
        CString::new(hex(&hash[..16])).unwrap()
    }

    // The guest buffers and the two checked ranges stay live for this call.
    unsafe fn write_capture(
        &self,
        writer: &mut impl Write,
        env: &Environment,
        reply: &Reply,
        id: &Digest,
        masked: &Digest,
    ) -> io::Result<()> {
        fn region(
            writer: &mut impl Write,
            name: &[u8],
            range: Range,
            pre: usize,
        ) -> io::Result<()> {
            let mut field = [0; 16];
            let len = name.len().min(15);
            field[..len].copy_from_slice(&name[..len]);
            writer.write_all(&field)?;
            writer.write_all(&range.offset.to_le_bytes())?;
            writer.write_all(&range.size.to_le_bytes())?;
            writer.write_all(&pre.to_le_bytes())
        }
        writer.write_all(b"DMJ5")?;
        writer.write_all(&(self.command as u32).to_le_bytes())?;
        for n in [
            self.code.offset,
            self.code.size,
            self.input_size,
            self.data_size,
        ] {
            writer.write_all(&n.to_le_bytes())?;
        }
        writer.write_all(id)?;
        writer.write_all(masked)?;
        writer.write_all(&self.data)?;
        writer.write_all(&self.capacity.to_le_bytes())?;
        writer.write_all(&reply.result.to_le_bytes())?;
        for r in [reply.code, reply.data] {
            writer.write_all(&r.offset.to_le_bytes())?;
            writer.write_all(&r.size.to_le_bytes())?;
        }
        let count = unsafe { g_nmod }.max(0) as usize;
        writer.write_all(&(count as u32 + 4).to_le_bytes())?;
        for i in 0..count {
            unsafe {
                let m = g_mod.add(i);
                region(
                    writer,
                    CStr::from_ptr((*m).name.as_ptr()).to_bytes(),
                    Range {
                        offset: (*m).base,
                        size: (*m).size,
                    },
                    (*m).patch_off.min(0).unsigned_abs() as usize,
                )?;
            }
        }
        region(writer, b"jit_rx", env.info.rx, 0)?;
        region(writer, b"jit_ro", env.info.ro, 0)?;
        region(
            writer,
            b"jit_tmem",
            unsafe { (*env.config.get()).transfer },
            0,
        )?;
        region(
            writer,
            b"jit_run",
            Range {
                offset: env.run as usize,
                size: 0,
            },
            0,
        )?;
        let mut write = |p: Input, size: usize| -> io::Result<()> {
            if size != 0 {
                writer.write_all(unsafe { core::slice::from_raw_parts(p.cast(), size) })?;
            }
            Ok(())
        };
        write(
            env.info.rx.offset.wrapping_add(reply.code.offset) as Input,
            reply.code.size,
        )?;
        write(
            env.info.ro.offset.wrapping_add(reply.data.offset) as Input,
            reply.data.size,
        )?;
        write(self.output, self.capacity)?;
        if self.input_size <= INPUT_LIMIT {
            write(self.input, self.input_size)?;
        }
        writer.flush()
    }

    #[cold]
    #[inline(never)]
    unsafe fn capture(&self, dir: &Path, env: &Environment, reply: &Reply) {
        static LOCK: Mutex<()> = Mutex::new(());
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        static ERROR: OnceLock<()> = OnceLock::new();
        if (reply.code.size != 0 && !reply.code.fits(env.info.rx.size))
            || (reply.data.size != 0 && !reply.data.fits(env.info.ro.size))
        {
            log!("[RED] jit capture: invalid output range");
            return;
        }
        let id = unsafe { self.input_id() };
        let masked = self.masked();
        let key = self.key(&masked, &id);
        let stem = key.to_str().unwrap();
        let _guard = LOCK.lock().unwrap();
        // Every occurrence matters to the layout builder, even when the
        // request file already exists from this or an earlier run.
        let spans = dir.join(format!("spans_{:x}.tsv", env.run));
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(spans) {
            let _ = writeln!(
                file,
                "{:x}\t{}\t{}\t{}\t{}\t{}\t{:x}\t{:x}",
                env.run,
                self.command,
                self.data_size,
                hex(&masked),
                hex(&self.data),
                hex(&id),
                reply.code.offset,
                reply.code.size
            );
        }
        let path = dir.join(format!("{stem}.jit"));
        if path.exists() {
            return;
        }
        let temp = dir.join(format!("{stem}.jit.{}.tmp", std::process::id()));
        let Ok(file) = File::create(&temp) else {
            ERROR.get_or_init(|| {
                let name = CString::new(dir.as_os_str().as_bytes()).unwrap();
                log!("[RED] jit capture cannot write to %s", name.as_ptr());
            });
            return;
        };
        let written =
            unsafe { self.write_capture(&mut BufWriter::new(file), env, reply, &id, &masked) };
        if written.is_err() || fs::rename(&temp, &path).is_err() {
            let _ = fs::remove_file(temp);
        }
        if LOGGED.fetch_add(1, Ordering::Relaxed) < 64 {
            log!(
                "jit capture: command %llu → %s (%llu bytes of code)",
                self.command,
                key.as_ptr(),
                reply.code.size
            );
        }
    }
}

fn capture_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("DM_JIT_CAPTURE").map(PathBuf::from))
        .as_deref()
}

unsafe extern "C" fn generate(
    code_out: *mut Range,
    data_out: *mut Range,
    handle: *mut Environment,
    cmd: u64,
    input: Input,
    input_size: usize,
    code_in: *const Range,
    data_in: *const Range,
    data: Input,
    data_size: usize,
    out: Ptr,
    capacity: usize,
) -> i32 {
    let env = unsafe { &*handle };
    let mut request = Request {
        command: cmd,
        input,
        input_size,
        code: unsafe { code_in.read_unaligned() },
        data: [0; 32],
        data_size,
        output: out,
        capacity,
    };
    if data_size != 0 {
        unsafe {
            ptr::copy_nonoverlapping(data.cast(), request.data.as_mut_ptr(), data_size.min(32))
        };
    }
    let mut reply = Reply {
        result: -1,
        ..Reply::default()
    };
    if let Some(plugin) = &env.plugin {
        let start = unsafe { now_ns() };
        let mut session = env.session.lock().unwrap();
        // Keep the write window confined to the plugin call. No Rust code
        // can unwind between changing and restoring the per-thread policy.
        let status = unsafe {
            pthread_jit_write_protect_np(0);
            let status = (plugin.generate)(
                &mut reply.result,
                &mut reply.code,
                &mut reply.data,
                env.config.get(),
                cmd,
                input,
                input_size,
                code_in,
                data_in,
                request.data.as_ptr().cast(),
                data_size,
                out,
                capacity,
            );
            pthread_jit_write_protect_np(1);
            status
        };
        let code = reply.code;
        if status == 0 && reply.result == 0 && code.size != 0 {
            if !code.fits(env.info.rx.size) {
                fatal!(
                    "jit::GenerateCode: the plugin returned code range %#llx + %#llx beyond the code memory",
                    code.offset,
                    code.size
                );
            }
            unsafe { sys_icache_invalidate((env.info.rx.offset + code.offset) as Ptr, code.size) };
        }
        let elapsed = unsafe { now_ns() }.wrapping_sub(start);
        let stats = &mut session[if cmd < 8 { cmd as usize } else { 0 }];
        stats.calls = stats.calls.wrapping_add(1);
        stats.bytes = stats.bytes.wrapping_add(code.size);
        stats.ns = stats.ns.wrapping_add(elapsed);
        let stats = *stats;
        drop(session);
        if should_log(stats.calls) {
            let (words, _) = request.data.as_chunks::<8>();
            log!(
                "jit::GenerateCode #%llu command %llu: in %p + %#zx, code in %#llx + %#llx, data %zu bytes %016llx %016llx, out %#zx → %d, code %#llx + %#llx, data %#llx + %#llx, %.2f ms (command %llu so far: %llu bytes, %.1f ms)",
                stats.calls,
                cmd,
                input,
                input_size,
                request.code.offset,
                request.code.size,
                data_size,
                u64::from_be_bytes(words[0]),
                u64::from_be_bytes(words[1]),
                capacity,
                reply.result,
                code.offset,
                code.size,
                reply.data.offset,
                reply.data.size,
                elapsed as f64 / 1e6,
                cmd,
                stats.bytes,
                stats.ns as f64 / 1e6
            );
        }
        if status != 0 {
            log!(
                "[RED] jit::GenerateCode: the plugin's wrapper failed (command %llu)",
                cmd
            );
            fatal!("jit::GenerateCode failed (the SDK aborts)");
        }
        if reply.result != 0 {
            log!(
                "[RED] jit::GenerateCode command %llu: the plugin returned %d (the service fails the request)",
                cmd,
                reply.result
            );
        }
        if let Some(dir) = capture_dir() {
            // Serialize the snapshot with further changes to plugin memory.
            let _guard = env.session.lock().unwrap();
            unsafe { request.capture(dir, env, &reply) };
        }
    } else {
        reply = unsafe { IMAGE.get().unwrap().serve(env, &request) };
    }
    if !code_out.is_null() {
        unsafe { code_out.write_unaligned(reply.code) }
    }
    if !data_out.is_null() {
        unsafe { data_out.write_unaligned(reply.data) }
    }
    reply.result
}

struct Relocation {
    at: usize,
    base: Option<usize>,
    offset: usize,
}
struct Row {
    reply: Reply,
    offset: usize,
    size: usize,
    relocations: Vec<Relocation>,
}
#[derive(Default)]
struct Image {
    layout: [usize; 3],
    masks: [Option<Digest>; 8],
    outcode: [Option<[usize; 3]>; 8],
    rows: HashMap<String, Row>,
    outputs: &'static [u8],
}

fn parse_hex(field: &str) -> Option<usize> {
    usize::from_str_radix(field.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
}

fn filename(dir: &CStr, name: &str) -> (PathBuf, CString) {
    let path = Path::new(OsStr::from_bytes(dir.to_bytes())).join(name);
    let cpath = CString::new(path.as_os_str().as_bytes()).unwrap();
    (path, cpath)
}

impl Image {
    fn read_row(&mut self, line: &str, path: Text) {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let parse_layout = |items: &[&str]| -> Option<[usize; 3]> {
            Some([
                parse_hex(items.first()?)?,
                parse_hex(items.get(1)?)?,
                parse_hex(items.get(2)?)?,
            ])
        };
        match fields.as_slice() {
            ["layout", items @ ..] => {
                if let Some(layout) = parse_layout(items) {
                    self.layout = layout;
                }
            }
            ["keydata", command, mask, ..] => {
                if let Ok(cmd @ 0..8) = command.parse::<usize>()
                    && mask.len() >= 64
                    && mask.is_ascii()
                {
                    let mut bytes = [0; 32];
                    for (i, b) in bytes.iter_mut().enumerate() {
                        *b = u8::from_str_radix(&mask[2 * i..2 * i + 2], 16)
                            .unwrap_or_else(|_| fatal!("%s: bad row", path));
                    }
                    self.masks[cmd] = Some(bytes);
                }
            }
            ["outcode", command, items @ ..] => {
                if let Ok(cmd @ 0..8) = command.parse::<usize>()
                    && let Some(layout) = parse_layout(items)
                {
                    self.outcode[cmd] = Some(layout);
                }
            }
            [
                "req",
                key,
                cmd,
                co,
                cs,
                ro,
                rs,
                result,
                offset,
                size,
                rest @ ..,
            ] if line.starts_with("req\t") => {
                let parse = || -> Option<Row> {
                    cmd.parse::<u64>().ok()?;
                    Some(Row {
                        reply: Reply {
                            code: Range {
                                offset: parse_hex(co)?,
                                size: parse_hex(cs)?,
                            },
                            data: Range {
                                offset: parse_hex(ro)?,
                                size: parse_hex(rs)?,
                            },
                            result: result.parse().ok()?,
                        },
                        offset: parse_hex(offset)?,
                        size: parse_hex(size)?,
                        relocations: vec![],
                    })
                };
                let mut row = parse().unwrap_or_else(|| fatal!("%s: bad row", path));
                if let Some(&items) = rest.first()
                    && items != "-"
                {
                    for spec in items.split_terminator(',') {
                        let parse = || {
                            let (at, target) = spec.split_once('=')?;
                            let (module, offset) = target.split_once('+')?;
                            Some((parse_hex(at)?, module, parse_hex(offset)?))
                        };
                        let Some((at, module, offset)) = parse() else {
                            let k = CString::new(*key).unwrap();
                            fatal!("%s: bad relocation in %s", path, k.as_ptr());
                        };
                        let base = if module == "jit_rx" {
                            None
                        } else {
                            // Module mappings are fixed for the layout's lifetime.
                            let found = (0..unsafe { g_nmod }).rev().find_map(|i| unsafe {
                                let m = g_mod.add(i as usize);
                                (CStr::from_ptr((*m).name.as_ptr()).to_bytes() == module.as_bytes())
                                    .then(|| (*m).base)
                            });
                            if found.is_none() {
                                let name = CString::new(module).unwrap();
                                fatal!(
                                    "%s: relocation into %s, which is not loaded",
                                    path,
                                    name.as_ptr()
                                );
                            }
                            found
                        };
                        row.relocations.push(Relocation { at, base, offset });
                    }
                }
                // Preserve the first hit, as in the service's linear search.
                self.rows.entry((*key).to_owned()).or_insert(row);
            }
            _ if line.starts_with("req\t") => fatal!("%s: bad row", path),
            _ => {}
        }
    }

    #[cold]
    fn load(dir: &CStr) -> Self {
        let (path, name) = filename(dir, "jit.tsv");
        let file = File::open(path).unwrap_or_else(|_| fatal!("jit: no %s", name.as_ptr()));
        let mut image = Self::default();
        for line in BufReader::new(file).lines() {
            let line = line.unwrap_or_else(|_| fatal!("%s: bad row", name.as_ptr()));
            image.read_row(&line, name.as_ptr());
        }
        let (path, name) = filename(dir, "jit.out");
        let file = File::open(path).unwrap_or_else(|_| fatal!("jit: no %s", name.as_ptr()));
        let size = file
            .metadata()
            .unwrap_or_else(|_| fatal!("jit: no %s", name.as_ptr()))
            .len() as usize;
        if size != 0 {
            let base = unsafe { mmap(ptr::null_mut(), size, 1, 2, file.as_raw_fd(), 0) };
            if base.addr() == usize::MAX || size > isize::MAX as usize {
                fatal!("jit: cannot map %s", name.as_ptr());
            }
            // SAFETY: The read-only private mapping belongs to IMAGE and
            // remains live until process exit, independently of the fd.
            image.outputs = unsafe { core::slice::from_raw_parts(base.cast(), size) };
        }
        let [rx, _, size] = image.layout;
        if size > rx {
            fatal!("jit: image exceeds code memory");
        }
        log!(
            "jit: serving %d requests from %s (image %#llx bytes, outputs %.1f MB): the plugin does not run",
            image.rows.len() as i32,
            dir.as_ptr(),
            size,
            image.outputs.len() as f64 / 1048576.0
        );
        image
    }

    unsafe fn map(&self, base: Ptr, dir: &CStr) {
        let size = self.layout[2];
        if size == 0 {
            return;
        }
        let (path, name) = filename(dir, "jit.img");
        let mut file = File::open(path).unwrap_or_else(|_| fatal!("jit: no %s", name.as_ptr()));
        // SAFETY: The loader reserved this exact region. Copy into writable
        // anonymous pages before sealing them for execution on macOS.
        if unsafe { mmap(base, size, RW, ANON_PRIVATE | FIXED, -1, 0) } != base {
            fatal!("jit: cannot map %s at %p", name.as_ptr(), base);
        }
        let bytes = unsafe { core::slice::from_raw_parts_mut(base.cast(), size) };
        if file.read_exact(bytes).is_err() {
            fatal!("jit: cannot read %s", name.as_ptr());
        }
        if unsafe { mprotect(base, size, 1 | EXEC) } != 0 {
            fatal!("jit: cannot seal the image at %p", base);
        }
        unsafe { sys_icache_invalidate(base, size) };
    }

    unsafe fn serve(&self, env: &Environment, req: &Request) -> Reply {
        static MISSES: AtomicU64 = AtomicU64::new(0);
        static SERVED: AtomicU64 = AtomicU64::new(0);
        let cmd = req.command;
        let index = cmd as usize;
        let id = unsafe { req.input_id() };
        let masked = if let Some(Some(mask)) = self.masks.get(index) {
            let mut bytes = req.data;
            for (b, m) in bytes.iter_mut().zip(mask) {
                *b &= m;
            }
            bytes
        } else {
            req.masked()
        };
        let key = req.key(&masked, &id);
        let text = key.to_str().unwrap();
        let Some(row) = self.rows.get(text) else {
            let miss = MISSES.fetch_add(1, Ordering::Relaxed) + 1;
            let (words, _) = req.data.as_chunks::<4>();
            log!(
                "[RED] jit::GenerateCode command %llu: request %s (data %08x %08x) is not in the image (miss %lu): capture it on the Mac (DM_JIT_CAPTURE) and rebuild the image",
                cmd,
                key.as_ptr(),
                u32::from_le_bytes(words[0]),
                u32::from_le_bytes(words[1]),
                miss
            );
            if !req.input.is_null()
                && req.input_size <= INPUT_LIMIT
                && let Some(dir) = std::env::var_os("DM_JIT_MISS_DUMP")
            {
                let bytes =
                    unsafe { core::slice::from_raw_parts(req.input.cast::<u8>(), req.input_size) };
                let _ = fs::write(PathBuf::from(dir).join(format!("miss_{text}.in")), bytes);
            }
            return Reply {
                code: Range {
                    offset: req.code.offset,
                    size: 0,
                },
                result: -1,
                ..Reply::default()
            };
        };
        let Reply { code, data, result } = row.reply;
        let bad_size = || {
            fatal!(
                "jit: request %s does not fit the buffers the game gave",
                key.as_ptr()
            )
        };
        if row.size > req.capacity
            || !data.fits(env.info.ro.size)
            || row.offset > self.outputs.len()
            || data.size > self.outputs.len() - row.offset
            || row.size > self.outputs.len() - row.offset - data.size
            || row
                .relocations
                .iter()
                .any(|r| r.at > req.capacity || req.capacity - r.at < 8)
        {
            bad_size();
        }
        let (ro, output) = self.outputs[row.offset..].split_at(data.size);
        if data.size != 0 {
            unsafe {
                ptr::copy_nonoverlapping(
                    ro.as_ptr(),
                    (env.info.ro.offset + data.offset) as *mut u8,
                    data.size,
                )
            };
        }
        let dest = req.output.cast::<u8>();
        if row.size != 0 {
            unsafe { ptr::copy_nonoverlapping(output.as_ptr(), dest, row.size) };
        }
        for relocation in &row.relocations {
            let value = relocation
                .base
                .unwrap_or(env.info.rx.offset)
                .wrapping_add(relocation.offset);
            unsafe {
                dest.add(relocation.at)
                    .cast::<usize>()
                    .write_unaligned(value)
            };
        }
        let asked = req.code.offset;
        if let Some(&Some([entries, count, size])) = self.outcode.get(index) {
            let Some(delta) = code.offset.checked_sub(asked) else {
                fatal!(
                    "jit: request %s lies at %#llx in the image, below the offset the game asks for (%#llx)",
                    key.as_ptr(),
                    code.offset,
                    asked
                );
            };
            let buffer = if row.size == 0 {
                &mut [][..]
            } else {
                unsafe { core::slice::from_raw_parts_mut(dest, row.size) }
            };
            let n = buffer
                .get(count..)
                .and_then(|s| s.first_chunk::<4>())
                .copied()
                .map_or(0, u32::from_le_bytes);
            if let Some(offsets) = buffer.get_mut(entries..) {
                for entry in offsets
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .take(n.saturating_sub(1) as usize)
                {
                    *entry = u32::from_le_bytes(*entry)
                        .wrapping_add(delta as u32)
                        .to_le_bytes();
                }
            }
            if let Some(length) = buffer
                .get_mut(size..)
                .and_then(|s| s.first_chunk_mut::<4>())
            {
                length.fill(0);
            }
        } else if code.offset != asked {
            fatal!(
                "jit: request %s lies at %#llx in the image, not at %#llx where the game asks, and the image has no outcode row for command %llu",
                key.as_ptr(),
                code.offset,
                asked,
                cmd
            );
        }
        let k = SERVED.fetch_add(1, Ordering::Relaxed) + 1;
        if should_log(k) {
            log!(
                "jit::GenerateCode #%lu command %llu: served %s, code %#llx + %#llx (asked at %#llx), %u relocations",
                k,
                cmd,
                key.as_ptr(),
                code.offset,
                code.size,
                asked,
                row.relocations.len() as u32
            );
        }
        Reply { code, data, result }
    }
}

// The four direct calls run on the caller's stack because plugin callbacks
// can switch coroutines. The other three use the normal host stack shim.
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_jit_services: [Entry; 7] = [
    service!(c"_ZN2nn3jit10InitializeEv", c"connects to the jit service; the host runs the plugin itself", initialize() -> u32),
    service!(c"_ZN2nn3jit8FinalizeEv", c"Initialize opened no session", finalize()),
    Entry::new(c"_ZN2nn3jit20CreateJitEnvironmentEPNS0_9JitHandleERKNS0_27JitEnvironmentConfigurationERKNS0_13JitPluginInfoEPvm", create as Input, c"the jit service: load the plugin NRO into the host and give it code memory the game can run"),
    Entry::new(c"_ZN2nn3jit21DestroyJitEnvironmentENS0_9JitHandleE", destroy as Input, c"unload the plugin and free its code memory"),
    service!(c"_ZN2nn3jit21GetJitEnvironmentInfoENS0_9JitHandleE", c"where the code and data memory are mapped in the game", get_info(*const Environment) -> Info),
    Entry::new(c"_ZN2nn3jit7ControlENS0_9JitHandleEmPKvmPvm", control as Input, c"the plugin's nnjitpluginControl"),
    Entry::new(c"_ZN2nn3jit12GenerateCodeEPNS0_9CodeRangeES2_NS0_9JitHandleEmPKvmRKS1_S7_S5_mPvm", generate as Input, c"the plugin's nnjitpluginGenerateCode, writing into the MAP_JIT code memory"),
];
