// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN shader loading and Metal function specialization. Function ownership
//! stays attached to the Metal object, so releasing a prewarm library also
//! releases its compiled variants. The submit path never looks up a library
//! while holding the descriptor publication lock.

use core::mem::MaybeUninit;

const SB: u64 = 16;
const SIMPLE: u64 = 63;
const BLEND: u64 = 64;
const ROUND: u64 = 128;

#[derive(Copy, Clone, Hash, Eq, PartialEq, Debug)]
struct Key {
    off: u64,
    mask: u32,
}

impl Key {
    // Mask off unused payloads. A partial SB mask must never collide with
    // the dynamic variant or the all-slots-fit fast path.
    fn new(bits: u64, mask: u32) -> Option<Self> {
        let mut off = bits & (SIMPLE & !SB);
        if bits & BLEND != 0 {
            off |= BLEND | (bits & (0xffff << 8));
        }
        if bits & ROUND != 0 {
            off |= ROUND | (bits & (0xff_ffff << 24));
        }
        if mask == u32::MAX {
            off |= SB;
        }
        (off != 0 || mask != 0).then_some(Self { off, mask })
    }

    fn direct(self) -> Option<usize> {
        (self.off <= SIMPLE && matches!(self.mask, 0 | u32::MAX)).then_some(self.off as usize)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Binding {
    kind: u8,
    rw: u8,
    _types: [u8; 2],
    reg: u16,
    aid: u16,
    _offset: u16,
    count: u16,
    _tail: [MaybeUninit<u8>; 16],
}

fn storage_masks(bindings: &[Binding], known_readonly: u32) -> (u32, u32) {
    let mut readonly = 0;
    let mut written = 0;
    let mut indirect = false;
    for b in bindings {
        if matches!(b.kind, 16 | 28 | 33) && b.rw != 0 {
            indirect = true;
        } else if b.kind == 6 && b.reg < 16 {
            let bit = 1 << b.reg;
            if b.rw != 0 && known_readonly & bit == 0 {
                written |= bit;
            } else {
                readonly |= bit;
            }
        }
    }
    (if indirect { 0 } else { readonly & !written }, written)
}

fn argument_bytes(bindings: &[Binding]) -> usize {
    bindings
        .iter()
        .map(|b| usize::from(b.aid) + usize::from(b.count.max(1)))
        .max()
        .unwrap_or(0)
        * 8
}

fn key_hex(bytes: [u8; 8]) -> [u8; 17] {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0; 17];
    for (i, b) in bytes.into_iter().enumerate() {
        out[2 * i] = DIGITS[usize::from(b >> 4)];
        out[2 * i + 1] = DIGITS[usize::from(b & 15)];
    }
    out
}

#[derive(Clone, Copy, Default, Debug)]
struct Targets {
    classes: u32,
    alpha: i32,
    logic: i32,
    dual: i32,
    no_depth: i32,
    targets: u32,
}

impl Targets {
    fn normalize(mut self) -> Self {
        if self.dual != 0 {
            self.classes = 0;
            self.logic = 0;
        }
        if self.logic == 0 {
            self.targets = 0;
        }
        self
    }

    fn key(self) -> u64 {
        u64::from(self.classes)
            | (u64::from(self.alpha != 0) << 16)
            | (u64::from(self.logic != 0) << 17)
            | (u64::from(self.dual != 0) << 18)
            | (u64::from(self.no_depth != 0) << 19)
            | (u64::from(self.targets & 255) << 24)
    }

    fn constants(self, mut write: impl FnMut(usize, bool)) {
        for n in 0..8 {
            write(208 + n, self.classes & (1 << n) != 0);
            write(224 + n, self.classes & (256 << n) != 0);
            write(200 + n, self.targets & (1 << n) != 0);
        }
        write(232, self.alpha != 0);
        write(233, self.logic != 0);
        write(234, self.dual != 0);
        write(235, self.no_depth == 0);
    }
}

// The bit patterns matter for NaN payloads and signed zeros. Keep previous
// uploads untouched while earlier draws in the same pass still read them.
#[repr(C)]
struct Upload<const N: usize> {
    gpu: u64,
    pass: u64,
    words: [u32; N],
}
impl<const N: usize> Upload<N> {
    fn update(&mut self, pass: u64, words: [u32; N], write: impl FnOnce(&[u32; N]) -> u64) -> u64 {
        if self.gpu == 0 || self.pass != pass || self.words != words {
            self.gpu = write(&words);
            self.pass = pass;
            self.words = words;
        }
        self.gpu
    }
}
fn bias_words(depth: Option<[f32; 2]>, fmt: u32, nvn_fmt: u32, offset: [f32; 3]) -> [u32; 8] {
    let [near, far] = depth.unwrap_or([0., 1.]);
    let [factor, units, clamp] = offset;
    let fixed = if fmt == 250 {
        1. / 65535.
    } else if matches!(nvn_fmt, 0x33 | 0x35) {
        1. / 16777215.
    } else {
        0.
    };
    [
        near,
        far - near,
        if near < far { near } else { far },
        if near > far { near } else { far },
        units,
        factor,
        clamp,
        fixed,
    ]
    .map(f32::to_bits)
}

#[cfg(feo_host_msl)]
mod host {
    use super::*;
    use crate::metal_library::{
        Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
    };
    use core::{
        ffi::{CStr, c_char, c_void},
        ptr::null_mut,
        sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering},
    };
    use std::{
        collections::HashMap,
        sync::{Mutex, OnceLock},
    };

    type Text = *const c_char;
    type Mwa = unsafe extern "C" fn() -> i32;
    type Error = *mut Id;
    type Compile = unsafe extern "C" fn(Id, Id, Id, Error) -> Id;

    #[repr(C)]
    struct Functions {
        key: *const c_void,
        lock: *mut u32,
        constants: *mut Id,
        empty: unsafe extern "C" fn() -> Id,
        workaround: Mwa,
        compiler: unsafe extern "C" fn() -> i32,
        compile: Compile,
        missing: unsafe extern "C" fn(Id) -> Id,
    }

    unsafe extern "C" {
        static feo_m3_functions: Functions;
        fn dm_log(format: Text, ...);
        fn objc_retain(obj: Id) -> Id;
        fn objc_autorelease(obj: Id) -> Id;
        fn objc_getAssociatedObject(obj: Id, key: *const c_void) -> Id;
        fn objc_setAssociatedObject(obj: Id, key: *const c_void, value: Id, policy: usize);
        fn objc_storeStrong(slot: *mut Id, obj: Id);
        fn objc_sync_enter(obj: Id) -> i32;
        fn objc_sync_exit(obj: Id) -> i32;
        fn os_unfair_lock_lock(lock: *mut u32);
        fn os_unfair_lock_unlock(lock: *mut u32);
        fn fc_host_mask(constants: Id) -> u32;
        fn feo_manifest_constant(cv: Id, key: *const c_void, idx: usize, kind: usize, value: u32);
        fn feo_manifest_defaults(cv: Id, key: *const c_void, mask: u32, mwa: Mwa);
        fn feo_manifest_specialize(
            cv: Id,
            key: *const c_void,
            mask: u32,
            off: u64,
            sb: u32,
            mwa: Mwa,
        ) -> Id;
    }

    macro_rules! log {
    ($fmt:literal $(, $value:expr)*) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $fmt, "\0").as_ptr().cast() $(,$value)*)
    };
}

    unsafe fn class(name: &CStr) -> Id {
        unsafe { objc_getClass(name.as_ptr()) }
    }
    unsafe fn is(obj: Id, name: &CStr) -> bool {
        unsafe { !obj.is_null() && send!(obj,c"isKindOfClass:",Id=>class(name);bool) }
    }
    unsafe fn new(name: &CStr) -> Owned {
        unsafe { Owned(send!(class(name),c"new";Id)) }
    }
    unsafe fn returned(obj: Id) -> Id {
        unsafe { objc_autorelease(objc_retain(obj)) }
    }
    unsafe fn text(obj: Id) -> Text {
        unsafe { send!(obj,c"UTF8String";Text) }
    }
    unsafe fn reason(error: Id) -> Text {
        unsafe { text(send!(error,c"localizedDescription";Id)) }
    }
    unsafe fn count(obj: Id) -> usize {
        unsafe { send!(obj,c"count";usize) }
    }
    unsafe fn get(map: Id, key: Id) -> Id {
        unsafe { send!(map,c"objectForKey:",Id=>key;Id) }
    }
    unsafe fn put(map: Id, key: Id, obj: Id) {
        unsafe { send!(map,c"setObject:forKey:",Id=>obj,Id=>key;()) }
    }
    unsafe fn ensure_dict(slot: *mut Id) -> Id {
        unsafe {
            if (*slot).is_null() {
                objc_storeStrong(slot, send!(class(c"NSMutableDictionary"),c"dictionary";Id));
            }
            *slot
        }
    }
    unsafe fn function(lib: Id, name: Id) -> Owned {
        unsafe { Owned(send!(lib,c"newFunctionWithName:",Id=>name;Id)) }
    }
    unsafe fn constants(f: Id) -> Id {
        unsafe { send!(f,c"functionConstantsDictionary";Id) }
    }
    unsafe fn library(fd: Id) -> Id {
        unsafe { send!(fd,c"library";Id) }
    }
    unsafe fn name(obj: Id) -> Id {
        unsafe { send!(obj,c"name";Id) }
    }
    unsafe fn underlying(fd: Id) -> Id {
        unsafe { send!(fd,c"functionDescriptor";Id) }
    }

    struct Lock(*mut u32);
    impl Lock {
        unsafe fn acquire(p: *mut u32) -> Self {
            unsafe { os_unfair_lock_lock(p) };
            Self(p)
        }
    }
    impl Drop for Lock {
        fn drop(&mut self) {
            unsafe { os_unfair_lock_unlock(self.0) }
        }
    }
    struct Monitor(Id);
    impl Monitor {
        unsafe fn enter(obj: Id) -> Self {
            unsafe { objc_sync_enter(obj) };
            Self(obj)
        }
    }
    impl Drop for Monitor {
        fn drop(&mut self) {
            unsafe {
                objc_sync_exit(self.0);
            }
        }
    }

    // MTLFunctionConstantValues compares by value. Keep an immutable snapshot
    // so that copying a descriptor does not change its canonical archive key.
    unsafe fn record(cv: Id) {
        unsafe {
            if cv.is_null() {
                return;
            }
            let hooks = &feo_m3_functions;
            let map = objc_getAssociatedObject(cv, hooks.key);
            if map.is_null() && !send!(cv,c"isEqual:",Id=>(hooks.empty)();bool) {
                return;
            }
            let _lock = Lock::acquire(hooks.lock);
            let table = ensure_dict(hooks.constants);
            if get(table, cv).is_null() {
                if count(map) == 0 {
                    put(table, cv, send!(class(c"NSDictionary"),c"dictionary";Id));
                } else {
                    let copy = Owned(send!(map,c"copy";Id));
                    put(table, cv, copy.0);
                }
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fc_lookup(cv: Id) -> Id {
        unsafe {
            if cv.is_null() {
                return send!(class(c"NSDictionary"),c"dictionary";Id);
            }
            let hooks = &feo_m3_functions;
            let _lock = Lock::acquire(hooks.lock);
            returned(get(*hooks.constants, cv))
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn4_spec_desc(ld: Id, cv: Id) -> Id {
        unsafe {
            let sd = send!(class(c"MTL4SpecializedFunctionDescriptor"),c"new";Id);
            send!(sd,c"setFunctionDescriptor:",Id=>ld;());
            send!(sd,c"setConstantValues:",Id=>cv;());
            record(cv);
            objc_autorelease(sd)
        }
    }

    static NOTES: Mutex<()> = Mutex::new(());
    static DEVICE: Mutex<()> = Mutex::new(());
    static DESCRIPTOR_KEY: u8 = 0;
    static DEVICE_KEY: u8 = 0;
    static COMPILED_KEY: u8 = 0;
    static VARIANT_KEY: u8 = 0;

    unsafe fn association(obj: Id, key: &'static u8) -> Id {
        unsafe { objc_getAssociatedObject(obj, core::ptr::from_ref(key).cast()) }
    }
    unsafe fn attach(obj: Id, key: &'static u8, value: Id) {
        unsafe { objc_setAssociatedObject(obj, core::ptr::from_ref(key).cast(), value, 1) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn4_note(f: Id, lib: Id, entry: Id, cv: Id) -> Id {
        unsafe {
            // Metal may share one function object between libraries. A generic
            // lookup must never overwrite a concurrently published specialization.
            if f.is_null()
                || lib.is_null()
                || entry.is_null()
                || (cv.is_null() && count(constants(f)) != 0)
            {
                return f;
            }
            let ld = new(c"MTL4LibraryFunctionDescriptor");
            send!(ld.0,c"setLibrary:",Id=>lib;());
            send!(ld.0,c"setName:",Id=>entry;());
            let desc = if cv.is_null() {
                ld.0
            } else {
                fn4_spec_desc(ld.0, cv)
            };
            let _guard = NOTES.lock().unwrap();
            if !cv.is_null()
                || !is(
                    association(f, &DESCRIPTOR_KEY),
                    c"MTL4SpecializedFunctionDescriptor",
                )
            {
                attach(f, &DESCRIPTOR_KEY, desc);
            }
            f
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn4_of(f: Id) -> Id {
        if f.is_null() {
            return null_mut();
        }
        let _guard = NOTES.lock().unwrap();
        unsafe { returned(association(f, &DESCRIPTOR_KEY)) }
    }

    unsafe fn compile(lib: Id, entry: Id, cv: Id, error: Error) -> Id {
        if lib.is_null() || entry.is_null() || cv.is_null() {
            return null_mut();
        }
        unsafe {
            fn4_note(
                (feo_m3_functions.compile)(lib, entry, cv, error),
                lib,
                entry,
                cv,
            )
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn_load(lib: Id, entry: Id, error: Error) -> Id {
        if lib.is_null() || entry.is_null() {
            return null_mut();
        }
        unsafe {
            let f = function(lib, entry);
            if f.0.is_null() {
                return null_mut();
            }
            let fc = constants(f.0);
            if count(fc) == 0 {
                return returned(fn4_note(f.0, lib, entry, null_mut()));
            }
            let hooks = &feo_m3_functions;
            let cv = new(c"MTLFunctionConstantValues");
            feo_manifest_defaults(cv.0, hooks.key, fc_host_mask(fc), hooks.workaround);
            if (hooks.compiler)() == 0 {
                return compile(lib, entry, cv.0, error);
            }
            // Metal 4 specializes the descriptor with the pipeline. Delay any
            // synchronous MTLDevice compilation until an actual fallback needs it.
            let base = function(lib, entry);
            if base.0.is_null() {
                if !error.is_null() {
                    *error = (hooks.missing)(entry)
                }
                return null_mut();
            }
            if count(constants(base.0)) == 0 {
                return returned(fn4_note(base.0, lib, entry, null_mut()));
            }
            {
                let _guard = DEVICE.lock().unwrap();
                if association(base.0, &DEVICE_KEY).is_null() {
                    let record = new(c"NSObject");
                    attach(base.0, &DEVICE_KEY, record.0)
                }
            }
            returned(fn4_note(base.0, lib, entry, cv.0))
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn_dev(f: Id) -> Id {
        if f.is_null() {
            return f;
        }
        unsafe {
            let holder = {
                let _guard = DEVICE.lock().unwrap();
                association(f, &DEVICE_KEY)
            };
            if holder.is_null() {
                return f;
            }
            let _monitor = Monitor::enter(holder);
            let cached = association(holder, &COMPILED_KEY);
            if !cached.is_null() {
                return returned(cached);
            }
            let fd = fn4_of(f);
            let ld = underlying(fd);
            let lib = library(ld);
            let entry = name(ld);
            let cv = send!(fd,c"constantValues";Id);
            if lib.is_null() || entry.is_null() || cv.is_null() {
                return f;
            }
            let mut error = null_mut();
            let compiled = compile(lib, entry, cv, &mut error);
            if compiled.is_null() {
                log!(
                    "[RED] function %s: specializing its function constants for an MTLDevice pipeline failed: %s",
                    text(name(f)),
                    reason(error)
                );
                return f;
            }
            attach(holder, &COMPILED_KEY, compiled);
            compiled
        }
    }

    // One cache per base descriptor. A simple mask hits a direct slot. The
    // larger blend and partial-SB key space allocates only on demand. Slots
    // never move or expire until the owning descriptor is destroyed.
    struct Variant {
        constants: Owned,
        descriptor: Owned,
        device: OnceLock<Owned>,
    }
    // SAFETY: all retained Metal objects here are immutable once published.
    // Device compilation is serialized by the per-entry OnceLock.
    unsafe impl Send for Variant {}
    unsafe impl Sync for Variant {}
    type Slot = OnceLock<Option<Box<Variant>>>;
    struct Variants {
        simple: [Slot; 64],
        others: Mutex<HashMap<Key, Box<Slot>>>,
    }
    impl Variants {
        fn slot(&self, key: Key) -> &Slot {
            if let Some(i) = key.direct() {
                return &self.simple[i];
            }
            let mut map = self.others.lock().unwrap();
            let slot: *const Slot = map.entry(key).or_default().as_ref();
            // Box storage is stable even when the hash table grows. No slot
            // can be removed while the parent descriptor is alive.
            unsafe { &*slot }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_drop_variants(ptr: *mut Variants) {
        if !ptr.is_null() {
            unsafe { drop(Box::from_raw(ptr)) }
        }
    }

    static VARIANTS: Mutex<()> = Mutex::new(());
    unsafe fn variants(fd: Id) -> *const Variants {
        unsafe {
            let _guard = VARIANTS.lock().unwrap();
            let owner = association(fd, &VARIANT_KEY);
            if !owner.is_null() {
                return send!(owner,c"variants";*const Variants);
            }
            let cache = Box::into_raw(Box::new(Variants {
                simple: [const { OnceLock::new() }; 64],
                others: Mutex::new(HashMap::new()),
            }));
            let owner = new(c"FeoFunctionVariants");
            send!(owner.0,c"setVariants:",*mut Variants=>cache;());
            attach(fd, &VARIANT_KEY, owner.0);
            cache
        }
    }

    unsafe fn declared(ld: Id) -> u32 {
        unsafe {
            if !is(ld, c"MTL4LibraryFunctionDescriptor") {
                return 0;
            }
            let base = function(library(ld), name(ld));
            fc_host_mask(constants(base.0))
        }
    }

    unsafe fn specialize(fd: Id, key: Key) -> Option<Variant> {
        unsafe {
            let hooks = &feo_m3_functions;
            let mut ld = fd;
            let mut copy = Owned(null_mut());
            if is(fd, c"MTL4SpecializedFunctionDescriptor") {
                let values = send!(fd,c"constantValues";Id);
                copy = Owned(send!(values,c"copy";Id));
                if !copy.0.is_null() {
                    let orig = fc_lookup(values);
                    if count(orig) != 0 {
                        let mutable = Owned(send!(orig,c"mutableCopy";Id));
                        objc_setAssociatedObject(copy.0, hooks.key, mutable.0, 1);
                    }
                }
                ld = underlying(fd);
            }
            let cv = feo_manifest_specialize(
                copy.0,
                hooks.key,
                declared(ld),
                key.off,
                key.mask,
                hooks.workaround,
            );
            if cv.is_null() {
                return None;
            }
            Some(Variant {
                constants: Owned(objc_retain(cv)),
                descriptor: Owned(objc_retain(fn4_spec_desc(ld, cv))),
                device: OnceLock::new(),
            })
        }
    }

    // The descriptor from fn4_of is retained through the caller's pool.
    // Resolve the variant entirely within that lifetime, retaining the result
    // independently for the caller, even if another thread replaces the note.
    unsafe fn with_variant(
        f: Id,
        bits: u64,
        sb: u32,
        select: impl FnOnce(&Variant) -> Id,
    ) -> Option<Id> {
        let key = Key::new(bits, sb)?;
        unsafe {
            let fd = fn4_of(f);
            if fd.is_null() {
                return None;
            }
            let slot = (*variants(fd)).slot(key);
            slot.get_or_init(|| specialize(fd, key).map(Box::new))
                .as_deref()
                .map(select)
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn4_of_b_sb(f: Id, off: u64, sb: u32) -> Id {
        unsafe {
            with_variant(f, off, sb, |v| returned(v.descriptor.0)).unwrap_or_else(|| fn4_of(f))
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn4_of_b(f: Id, off: u64) -> Id {
        unsafe { fn4_of_b_sb(f, off, if off & SB != 0 { u32::MAX } else { 0 }) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn_host_mask(f: Id) -> u32 {
        unsafe {
            let fd = fn4_of(f);
            declared(if is(fd, c"MTL4SpecializedFunctionDescriptor") {
                underlying(fd)
            } else {
                fd
            })
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn_dev_b_sb(f: Id, off: u64, sb: u32) -> Id {
        unsafe {
            let specialized = with_variant(f, off, sb, |v| {
                let compiled=v.device.get_or_init(||{
                let ld=underlying(v.descriptor.0);
                let mut error=null_mut();
                let compiled=(feo_m3_functions.compile)(library(ld),name(ld),v.constants.0,&mut error);
                if compiled.is_null(){
                    log!("[RED] function %s: specializing host function constants (%#llx, sb=%#x) failed: %s (its pipelines keep the defaults)",text(name(f)),off,sb,reason(error));
                }
                Owned(objc_retain(compiled))
            });
                returned(compiled.0)
            });
            specialized
                .filter(|value| !value.is_null())
                .unwrap_or_else(|| fn_dev(f))
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn_dev_b(f: Id, off: u64) -> Id {
        unsafe { fn_dev_b_sb(f, off, if off & SB != 0 { u32::MAX } else { 0 }) }
    }

    unsafe extern "C" {
        fn malloc(bytes: usize) -> Id;
        fn strlcpy(to: *mut c_char, from: Text, size: usize) -> usize;
        fn dm_sh_chain() -> Text;
        fn feo_manifest_extents(table: Id, name: Id, readonly: *mut u32) -> *mut u32;
        fn nvn_refl_from_json(
            json: Id,
            reflection: *mut Reflection,
            error: *mut c_char,
            len: i32,
        ) -> i32;
    }

    // Use the non-fragile ARM64 ivar offsets Clang exports for these
    // @public fields. This avoids all runtime ivar/selector lookups and
    // fails at link time if a field disappears. No ISA layout is assumed.
    macro_rules! field_name {
        (function) => {
            "fn"
        };
        (rt_metadata) => {
            "rtMetadata"
        };
        ($field:ident) => {
            stringify!($field)
        };
    }
    macro_rules! fields {
        ($name:ident, $class:literal, $($field:ident: $ty:ty),+ $(,)?) => {
            #[derive(Clone, Copy)]
            struct $name(Id);

            impl $name {
                $(
                    #[inline]
                    unsafe fn $field(self) -> *mut $ty {
                        unsafe extern "C" {
                            #[link_name = concat!("OBJC_IVAR_$_", $class, ".", field_name!($field))]
                            static OFFSET: i32;
                        }
                        // The object is borrowed from the named class or a
                        // subclass. Strong fields are set via objc_storeStrong.
                        unsafe { self.0.byte_offset(OFFSET as isize).cast() }
                    }
                )+
            }
        };
    }

    fields!(Shader, "NvShader",
        function: Id,  tf_fn: Id,  discard_fn: Id,  geo_fn: Id,  early_fn: Id,  u_name: Id,  ulib: Id,  ufn: Id,
        xlib: Id,  arg_len: usize,  builtin: Text,  rt_metadata: Id,  mesh_obj: Id,  geo_slot: *mut i16,
        cb_ext: *mut u32,  ventry: Id,  pentry: Id,  wlentry: Id,  vinentry: Id,  bcentry: Id,  bcventry: Id,
        bdlib: Id,  bcfn: Id,  bcvfn: Id,  alib: Id,  afn: Id,  llib: Id,  lfn: Id,  rf: Reflection,
        sb_ro: u32, geo_vertices: u32,  geo_invocations: u32,  geo_output: u32, geo_stride: u32,
        geo_index_stride: u32,  geo_words: u32,  tess_out_cp: u32,  tess_in_bytes: u32,
        tess_md: u32,  tess_mask: u32,  vs_dev_gen: u32,  tf_stride: [u16;4],  mesh_threads: u16,
        mesh_payload: u16, key: [u8;24], stage: i8,  layer_out: u8,  viewport_mask: u8,  gs_loc: i8,
        lay_loc: i8, u_side: u8, ulib_state: u8, u_alpha: u8, u_logic: u8, u_dual: u8, u_depth: u8,
        xlib_state: u8, early_read_only: u8, tess_ok: u8, has_pull: u8, bdlib_state: u8, has_bc: u8,
        afn_state: u8, has_alpha: u8, has_bz: u8, lfn_state: u8, has_logic: u8, mesh_kind: u8,
        mesh_notask: u8, depth_zero: u8, msl_lib: u8, noop_depth: u8, gs_comp: u8, lay_comp: u8,
    );
    fields!(ProgramObject, "NvProg", sh: [Id; 6], gs_miss: [u8; 17], stages: u8, cs_ro_pub: u8);

    #[repr(C)]
    struct Reflection {
        count: i32,
        abi: i32,
        _prefix: [MaybeUninit<u8>; 8],
        bindings: *const Binding,
        _body: [MaybeUninit<u8>; 258],
        fits: u8,
        _slots: [MaybeUninit<u8>; 11],
        discard: u8,
        smask: u8,
        color_mask: u8,
        color_known: u8,
        _color: [MaybeUninit<u8>; 6],
        depth: u8,
        _position: [MaybeUninit<u8>; 27],
        omap: u32,
        omap_known: u8,
        _rest: [MaybeUninit<u8>; 71],
    }
    const _: () = {
        assert!(size_of::<Binding>() == 28 && size_of::<Reflection>() == 408);
        assert!(core::mem::offset_of!(Reflection, fits) == 282);
        assert!(core::mem::offset_of!(Reflection, depth) == 304);
        assert!(core::mem::offset_of!(Reflection, omap) == 332);
    };

    impl Reflection {
        unsafe fn list(&self) -> &[Binding] {
            if self.count <= 0 {
                &[]
            } else {
                unsafe { core::slice::from_raw_parts(self.bindings, self.count as usize) }
            }
        }
    }
    impl Shader {
        unsafe fn key_ptr(self) -> Text {
            unsafe { self.key().cast() }
        }
        unsafe fn matches(self, f: Id) -> bool {
            unsafe {
                let rf = &*self.rf();
                rf.count == 0 || encoded_len(f, rf.abi) == *self.arg_len()
            }
        }
    }
    unsafe fn encoded_len(f: Id, index: i32) -> usize {
        unsafe {
            let encoder =
                Owned(send!(f,c"newArgumentEncoderWithBufferIndex:",usize=>index as usize;Id));
            send!(encoder.0,c"encodedLength";usize)
        }
    }
    // Reflection keys are immutable process-lifetime NSStrings, as they
    // were in the compiler's literal pool. Warm-up workers share them.
    struct Literal(Id);
    // SAFETY: only an immutable, retained NSString can enter this cache.
    unsafe impl Send for Literal {}
    unsafe impl Sync for Literal {}

    macro_rules! literal {
        ($text:literal) => {{
            static KEY: OnceLock<Literal> = OnceLock::new();
            KEY.get_or_init(|| Literal(objc_retain(string($text)))).0
        }};
    }

    unsafe fn dictionary(map: Id, k: Id) -> Id {
        unsafe {
            let obj = get(map, k);
            if is(obj, c"NSDictionary") {
                obj
            } else {
                null_mut()
            }
        }
    }
    unsafe fn flag(map: Id, k: Id) -> u8 {
        unsafe { u8::from(send!(get(map,k),c"boolValue";bool)) }
    }
    unsafe fn number(map: Id, k: Id) -> u32 {
        unsafe { send!(get(map,k),c"unsignedIntValue";u32) }
    }
    unsafe fn integer(map: Id, k: Id) -> i32 {
        unsafe { send!(get(map,k),c"intValue";i32) }
    }
    unsafe fn append(s: Id, suffix: &CStr) -> Id {
        unsafe { send!(s,c"stringByAppendingString:",Id=>string(suffix);Id) }
    }
    unsafe fn element(array: Id, n: usize) -> Id {
        unsafe { send!(array,c"objectAtIndex:",usize=>n;Id) }
    }
    unsafe fn equal(s: Id, other: Id) -> bool {
        unsafe { send!(s,c"isEqual:",Id=>other;bool) }
    }
    unsafe fn component(obj: Id) -> u8 {
        unsafe {
            let p = text(send!(get(obj, literal!(c"comp")),c"description";Id));
            if p.is_null() { 0 } else { *p as u8 }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn side_entry(side: Id, key: Id, own: Id) -> Id {
        unsafe {
            if is(side, c"NSDictionary") {
                let entry = get(side, key);
                if is(entry, c"NSString") && send!(entry,c"length";usize) != 0 {
                    return entry;
                }
            }
            own
        }
    }

    #[repr(C)]
    struct ShaderHooks {
        index: unsafe extern "C" fn(Id) -> u8,
        directory: unsafe extern "C" fn(u8) -> Id,
        extents: unsafe extern "C" fn(u8) -> Id,
        data: unsafe extern "C" fn(Id) -> Id,
        library: unsafe extern "C" fn(Id, Error) -> Id,
        missing: unsafe extern "C" fn(Text),
        zero: *const AtomicI32,
        generation: *const AtomicU32,
        loaded: *const AtomicI32,
        depth_warning: *const AtomicI32,
        cache: *mut Id,
        seen: *mut Id,
        cache_key: unsafe extern "C" fn(Id, i32, i32) -> Id,
        now: unsafe extern "C" fn() -> u64,
        libraries: *mut u64,
        elapsed: *mut u64,
    }
    unsafe extern "C" {
        static feo_m3_shaders: ShaderHooks;
    }

    unsafe fn shader_path(dir: Id, pc: Id, ext: &CStr) -> Id {
        unsafe {
            let path = append(dir, c"/");
            append(send!(path,c"stringByAppendingString:",Id=>pc;Id), ext)
        }
    }

    unsafe fn compact(pc: Id, index: u8) -> Owned {
        unsafe {
            let alloc = send!(class(c"NvShader"),c"alloc";Id);
            let object = Owned(send!(alloc,c"initCompact";Id));
            let s = Shader(object.0);
            *s.msl_lib() = index;
            *s.lay_loc() = -1;
            *s.gs_loc() = -1;
            strlcpy(s.key().cast(), text(pc), 24);
            object
        }
    }

    unsafe fn geometry(s: Shader, j: Id) {
        unsafe {
            if !get(j, literal!(c"geometry_reader")).is_null() {
                *s.geo_output() = number(j, literal!(c"geometry_output"));
            }
            let geo = dictionary(j, literal!(c"geometry"));
            if geo.is_null() {
                return;
            }
            *s.geo_vertices() = number(geo, literal!(c"vertices"));
            *s.geo_invocations() = number(geo, literal!(c"invocations"));
            *s.geo_output() = number(geo, literal!(c"output"));
            *s.geo_stride() = number(geo, literal!(c"stride"));
            *s.geo_index_stride() = number(geo, literal!(c"index_stride"));
            if get(geo, literal!(c"lean")).is_null() {
                return;
            }
            let reads = get(geo, literal!(c"capture_reads"));
            const WORDS: usize = 144;
            if !is(reads, c"NSArray") || count(reads) > WORDS {
                return;
            }
            // dealloc in NvShader owns this allocation, including empty captures.
            let slot = malloc(WORDS * size_of::<i16>()).cast::<i16>();
            if slot.is_null() {
                std::process::abort()
            }
            slot.write_bytes(0xff, WORDS);
            let n = count(reads);
            for i in 0..n {
                let k = send!(element(reads,i),c"intValue";i32) as usize;
                if k < WORDS {
                    *slot.add(k) = i as i16
                }
            }
            *s.geo_slot() = slot;
            *s.geo_words() = n as u32;
        }
    }

    unsafe fn tessellation(s: Shader, j: Id, stage: i32) -> bool {
        unsafe {
            let tess = dictionary(j, literal!(c"tess"));
            if tess.is_null()
                || !get(tess, literal!(c"unsupported")).is_null()
                || integer(tess, literal!(c"cp_slots")) != 33
                || integer(tess, literal!(c"patch_slots")) != 32
            {
                return false;
            }
            if stage == 3 || stage == 4 {
                *s.tess_md() = number(tess, literal!(c"md"));
                let has_mask = is(get(tess, literal!(c"md_mask")), c"NSNumber");
                if has_mask {
                    *s.tess_mask() = number(tess, literal!(c"md_mask"))
                }
                if stage == 3 {
                    *s.tess_out_cp() = number(tess, literal!(c"out_cp"));
                    *s.tess_in_bytes() = number(tess, literal!(c"in_bytes"));
                    *s.tess_ok() = u8::from((1..=32).contains(&*s.tess_out_cp()));
                } else {
                    *s.tess_ok() =
                        u8::from(is(get(tess, literal!(c"md")), c"NSNumber") && has_mask);
                }
            }
            stage == 4
        }
    }

    unsafe fn vertex_entries(s: Shader, j: Id, entry: Id, layer: bool, near_zero: bool) {
        unsafe {
            *s.layer_out() = u8::from(layer || flag(j, literal!(c"layer_out")) != 0);
            if layer {
                return;
            }
            *s.viewport_mask() = flag(j, literal!(c"viewport_mask"));
            let pull = dictionary(j, literal!(c"pull"));
            let vin = dictionary(j, literal!(c"vin"));
            *s.has_pull() = u8::from(!pull.is_null());
            let key = string(if near_zero { c"entry_z" } else { c"entry" });
            let wide = string(if near_zero {
                c"entry_z_wl"
            } else {
                c"entry_wl"
            });
            objc_storeStrong(s.pentry(), side_entry(pull, key, entry));
            objc_storeStrong(s.wlentry(), side_entry(pull, wide, append(entry, c"_wl")));
            objc_storeStrong(s.vinentry(), side_entry(vin, key, entry));
            let bias = dictionary(j, literal!(c"bias_depth"));
            if !bias.is_null() {
                objc_storeStrong(
                    s.bcentry(),
                    side_entry(bias, literal!(c"entry"), null_mut()),
                );
                objc_storeStrong(
                    s.bcventry(),
                    side_entry(bias, literal!(c"entry_v"), null_mut()),
                );
                *s.has_bc() = u8::from(!(*s.bcentry()).is_null());
            }
        }
    }

    unsafe fn fragment_entries(s: Shader, j: Id, lib: Id, pc: Id) {
        unsafe {
            let rf = &*s.rf();
            *s.noop_depth() = u8::from(
                rf.discard == 0
                    && rf.depth == 0
                    && rf.smask == 0
                    && !rf.list().iter().any(|b| b.rw != 0),
            );
            *s.has_alpha() = u8::from(!dictionary(j, literal!(c"alpha")).is_null());
            *s.has_bz() = flag(j, literal!(c"blend_zero"));
            *s.has_logic() = u8::from(!dictionary(j, literal!(c"logic")).is_null());
            let typed = get(j, literal!(c"entry_u"));
            if !is(typed, c"NSString") {
                return;
            }
            objc_storeStrong(s.u_name(), typed);
            *s.u_side() = flag(j, literal!(c"entry_u_side"));
            *s.u_alpha() = flag(j, literal!(c"entry_u_alpha"));
            *s.u_logic() = flag(j, literal!(c"entry_u_logic"));
            *s.u_dual() = flag(j, literal!(c"entry_u_dual"));
            *s.u_depth() = flag(j, literal!(c"entry_u_depth"));
            if *s.u_side() == 0 {
                objc_storeStrong(s.ulib(), lib);
                *s.ulib_state() = 1;
                if function(lib, typed).0.is_null() {
                    log!(
                        "[RED] shader %s: no typed-output entry point %s in its library",
                        text(pc),
                        text(typed)
                    );
                    objc_storeStrong(s.u_name(), null_mut());
                }
            }
        }
    }

    unsafe fn auxiliary(s: Shader, j: Id, lib: Id, pc: Id) {
        unsafe {
            if *s.mesh_notask() != 0 {
                let object = fn_load(lib, get(j, literal!(c"entry_object")), null_mut());
                objc_storeStrong(s.mesh_obj(), object);
                if object.is_null() {
                    log!(
                        "[RED] mesh shader %s: no object entry point (entry_object) in its library: its draws are skipped",
                        text(pc)
                    );
                }
            }
            let discard = get(j, literal!(c"entry_discard"));
            if !discard.is_null() {
                let f = fn_load(lib, discard, null_mut());
                objc_storeStrong(s.discard_fn(), f);
                if f.is_null() {
                    log!(
                        "[RED] shader %s: no rasterizer-discard entry point %s in its library",
                        text(pc),
                        text(discard)
                    )
                }
            }
            let feedback = get(j, literal!(c"entry_tf"));
            if !feedback.is_null() {
                let f = fn_load(lib, feedback, null_mut());
                objc_storeStrong(s.tf_fn(), f);
                let strides = get(j, literal!(c"tf_strides"));
                for b in 0..count(strides).min(4) {
                    (*s.tf_stride())[b] = send!(element(strides,b),c"unsignedIntValue";u32) as u16;
                }
                if f.is_null() {
                    log!(
                        "[RED] shader %s: no transform feedback entry point %s in its library",
                        text(pc),
                        text(feedback)
                    )
                }
            }
        }
    }

    // Reflected indices and Metal argument encoders must agree exactly. A larger
    // or smaller encoded layout makes subsequent indexed writes unsafe.
    unsafe fn validate_arguments(s: Shader) {
        unsafe {
            let rf = &*s.rf();
            if rf.count == 0 {
                return;
            }
            let length = encoded_len(*s.function(), rf.abi);
            let expected = argument_bytes(rf.list());
            *s.arg_len() = length;
            if length != expected {
                log!(
                    "FATAL shader %s has an unexpected argument buffer layout: encodedLength=%lu maxAid=%d",
                    s.key_ptr(),
                    length,
                    (expected / 8) as i32 - 1
                );
                std::process::abort();
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn shader_load_z(
        pc: Id,
        stage: i32,
        layer: i32,
        zero: i32,
        generation: u32,
    ) -> Id {
        unsafe {
            let hooks = &feo_m3_shaders;
            let index = (hooks.index)(pc);
            let dir = (hooks.directory)(index);
            let extents = (hooks.extents)(index);
            let data = (hooks.data)(shader_path(dir, pc, c".json"));
            let j = if data.is_null() {
                null_mut()
            } else {
                send!(class(c"NSJSONSerialization"),c"JSONObjectWithData:options:error:",Id=>data,usize=>0,Error=>null_mut();Id)
            };
            let chain = get(j, literal!(c"chain"));
            let matches = equal(chain, string(CStr::from_ptr(dm_sh_chain())));
            if stage == 2 {
                if j.is_null() {
                    return null_mut();
                }
                let slice = dictionary(j, literal!(c"gs_slice"));
                if matches && !slice.is_null() {
                    let object = compact(pc, index);
                    let s = Shader(object.0);
                    *s.stage() = 2;
                    *s.gs_loc() = integer(slice, literal!(c"loc")) as i8;
                    *s.gs_comp() = component(slice);
                    return returned(s.0);
                }
            }
            let mut error = null_mut();
            let lib = (hooks.library)(shader_path(dir, pc, c".metallib"), &mut error);
            if lib.is_null() || j.is_null() {
                log!(
                    "[RED] failed to load shader %s: %s",
                    text(pc),
                    if error.is_null() {
                        c"no reflection json".as_ptr()
                    } else {
                        reason(error)
                    }
                );
                (hooks.missing)(text(pc));
                return null_mut();
            }
            if !matches {
                log!(
                    "[RED] shader %s has translation chain version %s, but this host expects %s",
                    text(pc),
                    text(send!(chain,c"description";Id)),
                    dm_sh_chain()
                );
                return null_mut();
            }
            if layer != 0 && get(j, literal!(c"entry_layer")).is_null() {
                log!("[RED] vertex shader %s has no layer entry points", text(pc));
                return null_mut();
            }
            let object = compact(pc, index);
            let s = Shader(object.0);
            if stage == 6 {
                let rt = dictionary(j, literal!(c"rt"));
                if !rt.is_null() {
                    let copy = Owned(send!(rt,c"copy";Id));
                    objc_storeStrong(s.rt_metadata(), copy.0);
                    objc_storeStrong(s.ulib(), lib);
                }
            }
            if stage == 0 {
                let from = dictionary(j, literal!(c"layer_from"));
                if !from.is_null() {
                    *s.lay_loc() = integer(from, literal!(c"loc")) as i8;
                    *s.lay_comp() = component(from)
                }
            }
            let mut err = [0; 160];
            if nvn_refl_from_json(j, s.rf(), err.as_mut_ptr(), 160) != 0 {
                log!(
                    "[RED] shader %s reflection conversion failed: %s",
                    text(pc),
                    err.as_ptr()
                );
                return null_mut();
            }
            let mut entry = get(j, literal!(c"entry"));
            let z = get(j, literal!(c"entry_z"));
            let near_zero = zero != 0 && !z.is_null();
            *s.depth_zero() = u8::from(zero != 0);
            if stage == 0 {
                if generation == (*hooks.generation).load(Ordering::SeqCst) {
                    *s.vs_dev_gen() = generation;
                    (*hooks.loaded).fetch_add(1, Ordering::SeqCst);
                }
                if near_zero {
                    entry = z;
                } else if zero != 0 && (*hooks.depth_warning).fetch_add(1, Ordering::Relaxed) == 0 {
                    log!(
                        "[RED] vertex shader %s has no near=0 entry (entry_z): depth stays in the GL convention",
                        text(pc)
                    );
                }
                if layer != 0 {
                    entry = get(
                        j,
                        if zero != 0 {
                            literal!(c"entry_layer_z")
                        } else {
                            literal!(c"entry_layer")
                        },
                    )
                }
            }
            let mesh = dictionary(j, literal!(c"mesh_stage"));
            if !mesh.is_null() {
                let task = equal(get(mesh, literal!(c"kind")), literal!(c"ts"));
                *s.mesh_kind() = if task { 1 } else { 2 };
                *s.mesh_threads() = number(mesh, literal!(c"threads")) as u16;
                *s.mesh_payload() = number(mesh, literal!(c"payload")) as u16;
                *s.mesh_notask() = u8::from(!task && flag(mesh, literal!(c"task")) == 0);
                if !task && near_zero {
                    entry = z
                }
            }
            let capture = get(j, literal!(c"entry_geometry_capture"));
            if !capture.is_null() {
                let mut capture_error = null_mut();
                let f = fn_load(lib, capture, &mut capture_error);
                objc_storeStrong(s.geo_fn(), f);
                if f.is_null() {
                    log!(
                        "[RED] vertex shader %s: geometry capture entry failed: %s",
                        text(pc),
                        reason(capture_error)
                    )
                }
            }
            if tessellation(s, j, stage) && near_zero {
                entry = z
            }
            geometry(s, j);
            let mut failure = null_mut();
            let f = fn_load(lib, entry, &mut failure);
            if f.is_null() && !failure.is_null() {
                log!(
                    "[RED] shader %s: specializing its function constants failed: %s",
                    text(pc),
                    reason(failure)
                );
                objc_storeStrong(s.function(), function(lib, entry).0);
            } else {
                objc_storeStrong(s.function(), f);
            }
            if (*s.rf()).fits != 0 && fn_host_mask(*s.function()) & 64 == 0 {
                (*s.rf()).fits = 0
            }
            *s.stage() = stage as i8;
            objc_storeStrong(s.ventry(), entry);
            if stage == 0 {
                vertex_entries(s, j, entry, layer != 0, near_zero)
            }
            auxiliary(s, j, lib, pc);
            if stage == 1 {
                fragment_entries(s, j, lib, pc)
            }
            validate_arguments(s);
            let early = get(j, literal!(c"entry_early"));
            if stage == 1 && is(early, c"NSString") {
                let mut early_error = null_mut();
                let f = fn_load(lib, early, &mut early_error);
                if !f.is_null() && s.matches(f) {
                    objc_storeStrong(s.early_fn(), f);
                    *s.early_read_only() = flag(j, literal!(c"early_read_only"));
                } else {
                    log!(
                        "[RED] shader %s: early depth entry unavailable (%s)",
                        text(pc),
                        if early_error.is_null() {
                            c"argument buffer layout".as_ptr()
                        } else {
                            reason(early_error)
                        }
                    );
                }
            }
            *s.cb_ext() = feo_manifest_extents(extents, pc, s.sb_ro());
            returned(s.0)
        }
    }

    static PREFETCH: Mutex<()> = Mutex::new(());
    #[unsafe(no_mangle)]
    unsafe extern "C" fn progpf_first(pc: Id) -> i32 {
        unsafe {
            let _guard = PREFETCH.lock().unwrap();
            let slot = feo_m3_shaders.seen;
            if (*slot).is_null() {
                objc_storeStrong(slot, send!(class(c"NSMutableSet"),c"set";Id))
            }
            if send!(*slot,c"containsObject:",Id=>pc;bool) {
                return 0;
            }
            send!(*slot,c"addObject:",Id=>pc;());
            1
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn shader_load(pc: Id, stage: i32, layer: i32) -> Id {
        unsafe {
            let hooks = &feo_m3_shaders;
            shader_load_z(
                pc,
                stage,
                layer,
                (*hooks.zero).load(Ordering::SeqCst),
                (*hooks.generation).load(Ordering::SeqCst),
            )
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn shader_get_z(pc: Id, stage: i32, zero: i32) -> Id {
        unsafe {
            let hooks = &feo_m3_shaders;
            let generation = (*hooks.generation).load(Ordering::SeqCst);
            let key = (hooks.cache_key)(pc, stage, zero);
            let cache = ensure_dict(hooks.cache);
            let obj = get(cache, key);
            if !obj.is_null() {
                let s = Shader(obj);
                if stage == 0 && *s.vs_dev_gen() != generation {
                    *s.vs_dev_gen() = generation;
                    (*hooks.loaded).fetch_add(1, Ordering::SeqCst);
                }
                return returned(obj);
            }
            let start = (hooks.now)();
            let obj = shader_load_z(pc, stage, 0, zero, generation);
            if !obj.is_null() {
                progpf_first(key);
                put(cache, key, obj);
                *hooks.libraries += 1;
                *hooks.elapsed += (hooks.now)().wrapping_sub(start);
            }
            obj
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn shader_get(pc: Id, stage: i32) -> Id {
        unsafe { shader_get_z(pc, stage, (*feo_m3_shaders.zero).load(Ordering::SeqCst)) }
    }

    unsafe fn layer_shader(v: Shader) -> Id {
        unsafe {
            let hooks = &feo_m3_shaders;
            let zero = *v.depth_zero();
            let pc = string(CStr::from_ptr(v.key_ptr()));
            let key = append(pc, if zero != 0 { c"#lz" } else { c"#l" });
            let cache = *hooks.cache;
            let cached = get(cache, key);
            if !cached.is_null() {
                return returned(cached);
            }
            let obj = shader_load_z(
                pc,
                0,
                1,
                zero.into(),
                (*hooks.generation).load(Ordering::SeqCst),
            );
            if !obj.is_null() {
                put(cache, key, obj)
            }
            obj
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn prog_fold_gs(program: Id) {
        unsafe {
            let sh = ProgramObject(program).sh();
            let g = Shader((*sh)[2]);
            let v = Shader((*sh)[0]);
            if g.0.is_null()
                || !(*g.function()).is_null()
                || v.0.is_null()
                || *v.lay_loc() != *g.gs_loc()
                || *v.lay_comp() != *g.gs_comp()
            {
                return;
            }
            let layer = layer_shader(v);
            if layer.is_null() {
                return;
            }
            static LOGGED: AtomicI32 = AtomicI32::new(0);
            if LOGGED.swap(1, Ordering::Relaxed) == 0 {
                log!(
                    "geometry shader %s writes only the layer: vertex shader %s draws with its layer entry points instead (layered pass)",
                    g.key_ptr(),
                    v.key_ptr()
                );
            }
            objc_storeStrong(&raw mut (*sh)[0], layer);
            objc_storeStrong(&raw mut (*sh)[2], null_mut());
        }
    }

    #[repr(C)]
    struct Builtin {
        control: Text,
        entry: Text,
    }
    #[repr(C)]
    struct Program {
        magic: u32,
        count: u8,
        depth: u8,
        _pad: [MaybeUninit<u8>; 2],
        stages: [MaybeUninit<u64>; 12],
        serial: u64,
    }
    #[repr(C)]
    struct StageCache {
        serial: u64,
        generation: u64,
        mask: u8,
    }

    #[repr(C)]
    struct Programs {
        map: *const Builtin,
        n_builtin: usize,
        builtin_cache: *mut Id,
        builtin_lib: *mut Id,
        host_lib: unsafe extern "C" fn(Text, Error) -> Id,
        last: *mut *const Program,
        last_serial: *mut u64,
        last_gen: *mut u64,
        last_object: *mut Id,
        stage_cache: *mut StageCache,
        restore: unsafe extern "C" fn(u64) -> Id,
        read_map: unsafe extern "C" fn(),
        load_map: unsafe extern "C" fn(),
        stage: unsafe extern "C" fn(Id) -> Id,
        zero: unsafe extern "C" fn(*const Program) -> i32,
        color: unsafe extern "C" fn(Id, *const Program, u32),
        dump: unsafe extern "C" fn(*const Program, u32, Id),
        mode: unsafe extern "C" fn(Text, i32) -> i32,
        on: unsafe extern "C" fn(i32) -> i32,
    }
    unsafe extern "C" {
        static feo_m3_programs: Programs;
        static g_prog_ser_gen: AtomicU64;
        fn own_live_ref(serial: u64) -> Id;
        fn own_prog_pin(serial: u64);
        fn prog_serial_put(serial: u64, obj: Id);
        fn mtl_cs_sb_learn(serial: u64, ro: u32, wr: u32);
        fn stage_of(stage: Id) -> i32;
        fn prog_key(program: *const Program, i: u32, out: *mut u8) -> i32;
        fn getenv(key: Text) -> *mut c_char;
    }

    unsafe fn builtin_entry(ctl: Text) -> Option<Text> {
        unsafe {
            let hooks = &feo_m3_programs;
            let entries = core::slice::from_raw_parts(hooks.map, hooks.n_builtin);
            let wanted = CStr::from_ptr(ctl);
            entries
                .iter()
                .find(|e| CStr::from_ptr(e.control) == wanted)
                .map(|e| e.entry)
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn builtin_has(ctl: Text) -> i32 {
        i32::from(unsafe { builtin_entry(ctl) }.is_some())
    }

    unsafe fn builtin(key: Id) -> Id {
        unsafe {
            let Some(entry) = builtin_entry(text(key)) else {
                return null_mut();
            };
            let hooks = &feo_m3_programs;
            let cache = ensure_dict(hooks.builtin_cache);
            let found = get(cache, key);
            if !found.is_null() {
                return found;
            }
            if (*hooks.builtin_lib).is_null() {
                let mut error = null_mut();
                let lib = (hooks.host_lib)(c"builtin".as_ptr(), &mut error);
                if lib.is_null() {
                    log!(
                        "FATAL embedded compute kernel MSL compile failed: %s",
                        reason(error)
                    );
                    std::process::abort()
                }
                objc_storeStrong(hooks.builtin_lib, lib);
            }
            let obj = new(c"NvShader");
            let s = Shader(obj.0);
            objc_storeStrong(
                s.function(),
                function(*hooks.builtin_lib, string(CStr::from_ptr(entry))).0,
            );
            *s.stage() = 5;
            *s.builtin() = entry;
            put(cache, key, s.0);
            s.0
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cs_ro_publish(serial: u64, obj: Id) {
        unsafe {
            let program = ProgramObject(obj);
            if serial == 0 || obj.is_null() || *program.cs_ro_pub() != 0 {
                return;
            }
            *program.cs_ro_pub() = 1;
            let cs = Shader((*program.sh())[5]);
            if !cs.0.is_null() {
                let (ro, wr) = storage_masks((*cs.rf()).list(), *cs.sb_ro());
                mtl_cs_sb_learn(serial, ro, wr);
            }
        }
    }

    const MESH: u8 = 64;
    const UNKNOWN: u8 = 128;
    unsafe fn stage_bit(st: i32, stage: Id) -> u8 {
        if !(0..6).contains(&st) {
            return UNKNOWN;
        }
        let mesh = unsafe { equal(stage, literal!(c"mesh")) };
        (1 << st) | if mesh { MESH } else { 0 }
    }

    unsafe fn lookup_key(program: *const Program, i: u32) -> Option<([u8; 17], Id, Id)> {
        let mut md = [0; 8];
        unsafe {
            if prog_key(program, i, md.as_mut_ptr()) == 0 {
                return None;
            }
            let bytes = key_hex(md);
            let key = string(CStr::from_ptr(bytes.as_ptr().cast()));
            Some((bytes, key, (feo_m3_programs.stage)(key)))
        }
    }

    // Submit only. The raw result avoids a retain/release pair per draw. The
    // serial table, inline last-hit cache or enclosing pool keeps it alive.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn prog_get_ref(program: *const Program) -> Id {
        if program.is_null() {
            return null_mut();
        }
        unsafe {
            let hooks = &feo_m3_programs;
            let generation = g_prog_ser_gen.load(Ordering::SeqCst);
            let serial = (*program).serial;
            if *hooks.last == program
                && serial == *hooks.last_serial
                && generation == *hooks.last_gen
                && !(*hooks.last_object).is_null()
            {
                return *hooks.last_object;
            }
            if serial != 0 {
                let mut found = own_live_ref(serial);
                if found.is_null() && (*program).count == 0 {
                    found = (hooks.restore)(serial)
                }
                if !found.is_null() {
                    *hooks.last = program;
                    *hooks.last_serial = serial;
                    *hooks.last_gen = generation;
                    objc_storeStrong(hooks.last_object, found);
                    return found;
                }
            }
            (hooks.load_map)();
            let obj = new(c"NvProg");
            let pr = ProgramObject(obj.0);
            let zero = (hooks.zero)(program);
            for i in 0..u32::from((*program).count) {
                let Some((bytes, key, stage)) = lookup_key(program, i) else {
                    log!("FATAL program stage %u has no shader key", i);
                    std::process::abort()
                };
                if stage.is_null() {
                    let b = builtin(key);
                    if !b.is_null() {
                        objc_storeStrong(&raw mut (*pr.sh())[5], b);
                        *pr.stages() |= 1 << 5;
                    } else {
                        *pr.stages() |= UNKNOWN;
                        log!(
                            "[RED] shader %s is not in the shader map (DM_NVN_SHDUMP=directory saves its control section and code area)",
                            text(key)
                        );
                        (hooks.dump)(program, i, key);
                    }
                    continue;
                }
                let st = stage_of(stage);
                if st >= 6 {
                    log!("FATAL [RED] ray-tracing modules require a ray-tracing program builder");
                    std::process::abort()
                }
                *pr.stages() |= stage_bit(st, stage);
                let s = if st >= 0 {
                    shader_get_z(append(key, c"_b"), st, zero)
                } else {
                    null_mut()
                };
                if s.is_null() {
                    log!(
                        "[RED] shader %s (%s) failed to load: build the shaders with dm/gfx/tools/dmsh_build.py first",
                        text(key),
                        text(stage)
                    );
                    (feo_m3_shaders.missing)(text(key));
                    if st == 2 {
                        *pr.gs_miss() = bytes
                    }
                } else {
                    objc_storeStrong(&raw mut (*pr.sh())[st as usize], s);
                    if st == 5 {
                        (hooks.color)(s, program, i)
                    }
                }
            }
            prog_fold_gs(pr.0);
            if serial == 0 {
                return returned(pr.0);
            }
            if !(*pr.sh())[5].is_null() {
                cs_ro_publish(serial, pr.0)
            }
            prog_serial_put(serial, pr.0);
            pr.0
        }
    }

    // Bind lookahead uses only an already resolved program or its shader map.
    // Do not start prewarm, load a shader or create a library on this path.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn prog_stage_mask(program: *const Program) -> u8 {
        if program.is_null() {
            return 0;
        }
        unsafe {
            let hooks = &feo_m3_programs;
            let generation = g_prog_ser_gen.load(Ordering::SeqCst);
            let serial = (*program).serial;
            let slot = hooks.stage_cache.add((serial & 255) as usize);
            if serial != 0 && (*slot).serial == serial && (*slot).generation == generation {
                return (*slot).mask;
            }
            if serial != 0 {
                let pr = ProgramObject(own_live_ref(serial));
                if !pr.0.is_null() {
                    let mask = *pr.stages();
                    if mask != 0 {
                        *slot = StageCache {
                            serial,
                            generation,
                            mask,
                        };
                        return mask;
                    }
                    let stages = *pr.sh();
                    let mut mask = 0;
                    for (i, obj) in stages.into_iter().enumerate() {
                        if !obj.is_null() {
                            mask |= 1 << i
                        }
                    }
                    if !stages[4].is_null() && *Shader(stages[4]).mesh_kind() == 2 {
                        mask |= MESH
                    }
                    return mask;
                }
            }
            if (*program).count == 0 {
                return 0;
            }
            (hooks.read_map)();
            let mut mask = 0;
            for i in 0..u32::from((*program).count.min(6)) {
                mask |= match lookup_key(program, i) {
                    Some((_, _, stage)) if !stage.is_null() => stage_bit(stage_of(stage), stage),
                    Some((bytes, _, _)) if builtin_has(bytes.as_ptr().cast()) != 0 => 1 << 5,
                    _ => UNKNOWN,
                }
            }
            if serial != 0 {
                *slot = StageCache {
                    serial,
                    generation,
                    mask,
                }
            }
            mask
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn mtl_sub_stream_on() -> i32 {
        static MODE: AtomicI32 = AtomicI32::new(-1);
        unsafe {
            let mut mode = MODE.load(Ordering::Acquire);
            if mode < 0 {
                mode = if getenv(c"DM_NVN_CAPTURE".as_ptr()).is_null() {
                    (feo_m3_programs.mode)(c"DM_NVN_SUB_STREAM".as_ptr(), 1)
                } else {
                    0
                };
                MODE.store(mode, Ordering::Release);
            }
            (feo_m3_programs.on)(mode)
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn mtl_prog_snapshot_pin(copy: *mut Program, source: *const Program) {
        unsafe {
            core::ptr::copy(source, copy, 1);
            if (*source).serial == 0 {
                log!("FATAL cannot retain a program without an initialization serial");
                std::process::abort()
            }
            own_prog_pin((*source).serial);
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn mtl_prog_snapshot(copy: *mut Program, source: *const Program) {
        unsafe {
            // Pin first, so a retired serial stays retired when prog_get stores it.
            mtl_prog_snapshot_pin(copy, source);
            prog_get_ref(copy);
        }
    }

    unsafe fn specialize_targets(lib: Id, entry: Id, plan: Targets, error: Error) -> Id {
        unsafe {
            let hooks = &feo_m3_functions;
            let cv = new(c"MTLFunctionConstantValues");
            plan.constants(|index, enabled| {
                feo_manifest_constant(cv.0, hooks.key, index, 53, u32::from(enabled))
            });
            let f = function(lib, entry);
            if fc_host_mask(constants(f.0)) & 256 != 0 {
                feo_manifest_constant(
                    cv.0,
                    hooks.key,
                    220,
                    53,
                    u32::from((hooks.workaround)() != 0),
                );
            }
            compile(lib, entry, cv.0, error)
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn side_spec(
        lib: Id,
        entry: Id,
        classes: u32,
        alpha: i32,
        logic: i32,
        dual: i32,
        no_depth: i32,
        targets: u32,
        error: Error,
    ) -> Id {
        unsafe {
            specialize_targets(
                lib,
                entry,
                Targets {
                    classes,
                    alpha,
                    logic,
                    dual,
                    no_depth,
                    targets,
                },
                error,
            )
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn fn_args_match(obj: Id, f: Id) -> i32 {
        unsafe { i32::from(Shader(obj).matches(f)) }
    }

    static SIDE: Mutex<()> = Mutex::new(());
    static TYPED: Mutex<()> = Mutex::new(());
    static ALPHA: Mutex<()> = Mutex::new(());
    static LOGIC: Mutex<()> = Mutex::new(());
    static BIAS: Mutex<()> = Mutex::new(());

    unsafe fn side_library(s: Shader, suffix: &CStr, error: Error) -> Id {
        unsafe {
            let hooks = &feo_m3_shaders;
            let dir = (hooks.directory)(*s.msl_lib());
            let bytes = CStr::from_ptr(s.key_ptr()).to_bytes();
            let mut key = [0u8; 24];
            let len = if bytes.len() > 2 {
                bytes.len() - 2
            } else {
                bytes.len()
            };
            key[..len].copy_from_slice(&bytes[..len]);
            let base = string(CStr::from_ptr(key.as_ptr().cast()));
            (hooks.library)(shader_path(dir, base, suffix), error)
        }
    }
    unsafe fn bx_library(s: Shader, error: Error) -> Id {
        let _guard = SIDE.lock().unwrap();
        unsafe {
            if *s.xlib_state() == 0 {
                let lib = side_library(s, c"_bx.metallib", error);
                objc_storeStrong(s.xlib(), lib);
                *s.xlib_state() = if lib.is_null() { 2 } else { 1 };
            }
            *s.xlib()
        }
    }

    fn report(n: u32) -> bool {
        n <= 3 || n.is_power_of_two()
    }
    unsafe fn diagnostic(error: Id) -> (Text, Text) {
        if error.is_null() {
            (c"".as_ptr(), c"".as_ptr())
        } else {
            (c": ".as_ptr(), unsafe { reason(error) })
        }
    }
    const LAYOUT: &CStr = c"its argument buffer differs from the base library's";

    unsafe fn boxed(n: u64) -> Id {
        unsafe { send!(class(c"NSNumber"),c"numberWithUnsignedLongLong:",u64=>n;Id) }
    }
    unsafe fn cached_result(f: Id, sentinel: Id) -> Id {
        if f == sentinel {
            null_mut()
        } else {
            unsafe { returned(f) }
        }
    }

    // Retain the first completed result. Library loads and specialization stay
    // outside the typed cache lock: warm-up and submission can compile in parallel.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn typed_fn(
        obj: Id,
        classes: u32,
        alpha: i32,
        logic: i32,
        dual: i32,
        no_depth: i32,
        targets: u32,
    ) -> Id {
        unsafe {
            let s = Shader(obj);
            if (*s.u_name()).is_null()
                || (alpha != 0 && *s.u_alpha() == 0)
                || (logic != 0 && *s.u_logic() == 0)
                || (dual != 0 && *s.u_dual() == 0)
                || (no_depth != 0 && *s.u_depth() == 0)
            {
                return null_mut();
            }
            let plan = Targets {
                classes,
                alpha,
                logic,
                dual,
                no_depth,
                targets,
            }
            .normalize();
            let key = boxed(plan.key());
            let sentinel = send!(class(c"NSNull"),c"null";Id);
            let mut error = null_mut();
            let (mut lib, needs_load) = {
                let _guard = TYPED.lock().unwrap();
                let cached = get(*s.ufn(), key);
                if !cached.is_null() {
                    return cached_result(cached, sentinel);
                }
                (*s.ulib(), *s.ulib_state() == 0)
            };
            if needs_load {
                let loaded = bx_library(s, &mut error);
                let first;
                {
                    let _guard = TYPED.lock().unwrap();
                    first = *s.ulib_state() == 0;
                    if first {
                        objc_storeStrong(s.ulib(), loaded);
                        *s.ulib_state() = if loaded.is_null() { 2 } else { 1 };
                    }
                    lib = *s.ulib();
                }
                if first && !lib.is_null() {
                    static TOTAL: AtomicU32 = AtomicU32::new(0);
                    let n = TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
                    if report(n) {
                        log!(
                            "typed outputs: side library of %s loaded for target classes 0x%x%s%s (%d shaders so far)",
                            s.key_ptr(),
                            plan.classes,
                            if dual != 0 {
                                c" (dual-source)".as_ptr()
                            } else {
                                c"".as_ptr()
                            },
                            if no_depth != 0 {
                                c" (no depth)".as_ptr()
                            } else {
                                c"".as_ptr()
                            },
                            n
                        );
                    }
                }
            }
            let mut f = null_mut();
            let issue = if lib.is_null() {
                Some(c"no side library")
            } else {
                f = specialize_targets(lib, *s.u_name(), plan, &mut error);
                if f.is_null() {
                    Some(c"it did not specialize")
                } else if !s.matches(f) {
                    Some(LAYOUT)
                } else {
                    None
                }
            };
            if let Some(why) = issue {
                let (sep, desc) = diagnostic(error);
                log!(
                    "[RED] shader %s: its typed-output entry point is not usable for target classes 0x%x, alpha test %d, logic operation %d, dual-source %d, no-depth %d (%s%s%s)",
                    s.key_ptr(),
                    plan.classes,
                    alpha,
                    plan.logic,
                    dual,
                    no_depth,
                    why.as_ptr(),
                    sep,
                    desc
                );
                f = sentinel;
            }
            let _guard = TYPED.lock().unwrap();
            let cache = ensure_dict(s.ufn());
            let cached = get(cache, key);
            if cached.is_null() {
                put(cache, key, f)
            } else {
                f = cached
            }
            cached_result(f, sentinel)
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn at_fn(obj: Id, base: Id) -> Id {
        unsafe {
            let s = Shader(obj);
            if base.is_null() || base != *s.function() || *s.has_alpha() == 0 {
                return null_mut();
            }
            let _guard = ALPHA.lock().unwrap();
            if *s.afn_state() == 0 {
                *s.afn_state() = 2;
                let mut error = null_mut();
                let lib = bx_library(s, &mut error);
                let issue = if lib.is_null() {
                    Some(c"no library")
                } else {
                    let f = fn_load(lib, append(name(base), c"_a"), &mut error);
                    if f.is_null() {
                        Some(c"no entry point")
                    } else if !s.matches(f) {
                        Some(LAYOUT)
                    } else {
                        objc_storeStrong(s.afn(), f);
                        None
                    }
                };
                if let Some(why) = issue {
                    static FAIL: AtomicU32 = AtomicU32::new(0);
                    if FAIL.fetch_add(1, Ordering::Relaxed) < 8 {
                        let (sep, desc) = diagnostic(error);
                        log!(
                            "[RED] alpha test entry points of %s not usable (%s%s%s): its alpha-tested draws go without the test",
                            s.key_ptr(),
                            why.as_ptr(),
                            sep,
                            desc
                        );
                    }
                } else {
                    *s.afn_state() = 1;
                    objc_storeStrong(s.alib(), lib);
                    static TOTAL: AtomicU32 = AtomicU32::new(0);
                    let n = TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
                    if report(n) {
                        log!(
                            "alpha test: side library of %s loaded (%d shaders so far)",
                            s.key_ptr(),
                            n
                        )
                    }
                }
            }
            if *s.afn_state() == 1 {
                returned(*s.afn())
            } else {
                null_mut()
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn lo_fn(obj: Id, base: Id, targets: u32) -> Id {
        unsafe {
            let s = Shader(obj);
            if base.is_null() || base != *s.function() || *s.has_logic() == 0 {
                return null_mut();
            }
            let entry = append(name(base), c"_l");
            if entry.is_null() {
                return null_mut();
            }
            let _guard = LOGIC.lock().unwrap();
            let mut error = null_mut();
            let mut issue = None;
            if *s.lfn_state() == 0 {
                *s.lfn_state() = 2;
                let lib = bx_library(s, &mut error);
                objc_storeStrong(s.llib(), lib);
                if lib.is_null() {
                    issue = Some(c"no library")
                } else {
                    *s.lfn_state() = 1;
                    ensure_dict(s.lfn());
                    static TOTAL: AtomicU32 = AtomicU32::new(0);
                    let n = TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
                    if report(n) {
                        log!(
                            "logic operation: side library of %s loaded (%d shaders so far)",
                            s.key_ptr(),
                            n
                        )
                    }
                }
            }
            if *s.lfn_state() == 1 {
                let key = boxed(u64::from(targets & 255));
                let cached = get(*s.lfn(), key);
                if !cached.is_null() {
                    return returned(cached);
                }
                let plan = Targets {
                    logic: 1,
                    targets,
                    ..Targets::default()
                };
                let f = specialize_targets(*s.llib(), entry, plan, &mut error);
                if !f.is_null() && s.matches(f) {
                    put(*s.lfn(), key, f);
                    return f;
                }
                issue = Some(if f.is_null() {
                    c"no entry point"
                } else {
                    LAYOUT
                });
                *s.lfn_state() = 2;
            }
            if let Some(why) = issue {
                static FAIL: AtomicU32 = AtomicU32::new(0);
                if FAIL.fetch_add(1, Ordering::Relaxed) < 8 {
                    let (sep, desc) = diagnostic(error);
                    log!(
                        "[RED] logic operation entry points of %s not usable (%s%s%s): its draws go with COPY",
                        s.key_ptr(),
                        why.as_ptr(),
                        sep,
                        desc
                    );
                }
            }
            null_mut()
        }
    }

    #[repr(C)]
    struct Bias {
        functions: *mut Id,
        initialized: *mut i32,
        loaded: *mut u64,
        failures: *mut u64,
    }

    unsafe extern "C" {
        static feo_m3_bias: Bias;
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn bc_fs_fn(mode: u8) -> Id {
        if !(1..=3).contains(&mode) {
            return null_mut();
        }
        let _guard = BIAS.lock().unwrap();
        unsafe {
            let cache = &feo_m3_bias;
            if *cache.initialized == 0 {
                *cache.initialized = 1;
                let mut error = null_mut();
                let lib = (feo_m3_programs.host_lib)(c"bias_clamp".as_ptr(), &mut error);
                let mut missing = lib.is_null();
                if !missing {
                    for (i, entry) in [c"bc_fs_greater", c"bc_fs_less", c"bc_fs_any"]
                        .into_iter()
                        .enumerate()
                    {
                        let f = fn_load(lib, string(entry), &mut error);
                        objc_storeStrong(cache.functions.add(i + 1), f);
                        missing |= f.is_null();
                    }
                }
                if missing {
                    log!(
                        "[RED] bias_clamp host shader library failed to load: %s",
                        if error.is_null() {
                            c"missing entry".as_ptr()
                        } else {
                            reason(error)
                        }
                    )
                }
            }
            returned(*cache.functions.add(mode as usize))
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn bc_vs_fn(obj: Id, vin: i32) -> Id {
        unsafe {
            let s = Shader(obj);
            if obj.is_null() || *s.has_bc() == 0 || *s.layer_out() != 0 {
                return null_mut();
            }
            let _guard = BIAS.lock().unwrap();
            let cache = &feo_m3_bias;
            if *s.bdlib_state() == 0 {
                *s.bdlib_state() = 2;
                let mut error = null_mut();
                let lib = side_library(s, c"_bd.metallib", &mut error);
                let f = fn_load(lib, *s.bcentry(), &mut error);
                if !f.is_null() && s.matches(f) {
                    objc_storeStrong(s.bdlib(), lib);
                    objc_storeStrong(s.bcfn(), f);
                    if !(*s.bcventry()).is_null() {
                        objc_storeStrong(s.bcvfn(), fn_load(lib, *s.bcventry(), &mut error));
                    }
                    *s.bdlib_state() = 1;
                    *cache.loaded += 1;
                } else {
                    *cache.failures += 1;
                    if *cache.failures <= 8 {
                        let why = if lib.is_null() {
                            c"no library"
                        } else if f.is_null() {
                            c"no entry point"
                        } else {
                            LAYOUT
                        };
                        let (sep, desc) = diagnostic(error);
                        log!(
                            "[RED] bias-clamp library of %s not usable (%s%s%s): falling back to hardware depth bias",
                            s.key_ptr(),
                            why.as_ptr(),
                            sep,
                            desc
                        );
                    }
                }
            }
            if *s.bdlib_state() != 1 {
                return null_mut();
            }
            returned(if vin != 0 && !(*s.bcvfn()).is_null() {
                *s.bcvfn()
            } else {
                *s.bcfn()
            })
        }
    }

    // All four slots belong to the replay state. Only the submit thread
    // mutates them. The renderer holds every arena until submission completes.
    #[repr(C)]
    struct Arena {
        _offset: usize,
        cpu: *mut u8,
        gpu: u64,
    }
    #[repr(C)]
    struct Fragment {
        alpha: *mut Upload<2>,
        blend: *mut Upload<2>,
        logic: *mut Upload<36>,
        bias: *mut Upload<8>,
        take: unsafe extern "C" fn(usize, *mut Id) -> Arena,
        rounding: *const AtomicI32,
        override_half: *const AtomicI32,
        half_rtz: *const i32,
        warnings: *const AtomicI32,
    }
    unsafe extern "C" {
        static feo_m3_fragment: Fragment;
        fn feo_pipeline_alpha(
            colors: *const u32,
            map: *const u8,
            func: u32,
            components: u32,
        ) -> i32;
        fn feo_pipeline_logic(
            key: *const c_void,
            outputs: u32,
            merged: i32,
            typed: i32,
            alpha: i32,
            side: i32,
        ) -> i32;
        fn feo_pipeline_masks(colors: *const u32, out: *mut u32);
        fn feo_pipeline_zero(
            colors: *const u32,
            map: *const u8,
            enabled: u32,
            states: *const u64,
        ) -> u32;
        fn feo_pipeline_round(
            colors: *const u32,
            map: *const u8,
            enabled: u32,
            states: *const u64,
            logic: i32,
            half: unsafe extern "C" fn() -> i32,
        ) -> u32;
    }

    unsafe fn first_warning(index: usize) -> bool {
        unsafe { (*feo_m3_fragment.warnings.add(index)).fetch_add(1, Ordering::Relaxed) == 0 }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_alpha_key(
        obj: Id,
        colors: *const u32,
        map: *const u8,
        func: u32,
    ) -> u32 {
        if obj.is_null() || func == 0 || func == 8 {
            return 0;
        }
        unsafe {
            let s = Shader(obj);
            let rf = &*s.rf();
            let components = if rf.omap_known == 0 {
                u32::MAX
            } else {
                rf.omap
            };
            if feo_pipeline_alpha(colors, map, func, components) == 0 {
                return 0;
            }
            if *s.has_alpha() != 0 {
                return 1;
            }
            if first_warning(128) {
                log!(
                    "[RED] shader %s draws with alpha function %u but has no alpha test entry point (its colour 0 has no float alpha): drawn without the test",
                    s.key_ptr(),
                    func
                );
            }
            0
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_logic_key(
        key: *const c_void,
        obj: Id,
        merged: i32,
        op: u32,
    ) -> u32 {
        if obj.is_null() || op == 3 {
            return 0;
        }
        unsafe {
            let s = Shader(obj);
            let rf = &*s.rf();
            let outputs = if rf.color_known == 0 {
                u32::MAX
            } else {
                rf.color_mask.into()
            };
            let result = feo_pipeline_logic(
                key,
                outputs,
                merged,
                (*s.u_logic()).into(),
                (*s.u_alpha()).into(),
                (*s.has_logic()).into(),
            );
            if matches!(result, 133..=135 | 142) && first_warning(result as usize) {
                match result {
                    133 => log!(
                        "[RED] shader %s draws with logic operation %u into a target with no bits to combine (floating point, sRGB, signed) or an integer target it has no entry point for: drawn with COPY",
                        s.key_ptr(),
                        op
                    ),
                    134 => log!(
                        "[RED] logic operation %u in a merged pass (shader %s): drawn with COPY",
                        op,
                        s.key_ptr()
                    ),
                    135 => log!(
                        "[RED] shader %s draws with logic operation %u but has no logic operation entry point: drawn with COPY",
                        s.key_ptr(),
                        op
                    ),
                    _ => log!(
                        "[RED] shader %s draws with logic operation %u and an alpha test, which no library combines: drawn with COPY",
                        s.key_ptr(),
                        op
                    ),
                }
            }
            u32::from(result == 1)
        }
    }

    // The host resets these two diagnostic overrides when the device is
    // replaced. A missing half override follows the actual hardware probe.
    unsafe fn env_mode(key: &CStr) -> i32 {
        unsafe {
            let value = getenv(key.as_ptr());
            if !value.is_null() {
                match CStr::from_ptr(value).to_bytes() {
                    b"0" => return 0,
                    b"1" => return 1,
                    _ => (),
                }
            }
            -1
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn rop_f16_need() -> i32 {
        unsafe {
            let fragment = &feo_m3_fragment;
            let state = &*fragment.override_half;
            let mut mode = state.load(Ordering::Relaxed);
            if mode == -2 {
                mode = env_mode(c"DM_NVN_ROP_F16");
                if state
                    .compare_exchange(-2, mode, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                    && mode >= 0
                {
                    let desc = if mode != 0 {
                        c"truncated toward zero in shaders"
                    } else {
                        c"keep Apple's conversion"
                    };
                    log!(
                        "DM_NVN_ROP_F16=%d: 16-bit float targets %s",
                        mode,
                        desc.as_ptr()
                    );
                }
            }
            if mode >= 0 {
                mode
            } else {
                i32::from(*fragment.half_rtz == 0)
            }
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn rop_on() -> i32 {
        unsafe {
            let state = &*feo_m3_fragment.rounding;
            let mut enabled = state.load(Ordering::Relaxed);
            if enabled < 0 {
                enabled = i32::from(env_mode(c"DM_NVN_ROP_ROUND") != 0);
                if state
                    .compare_exchange(-1, enabled, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                    && enabled == 0
                {
                    log!(
                        "DM_NVN_ROP_ROUND=0: colours go into normalized and 16-bit float targets as Apple's GPU converts them"
                    );
                }
            }
            enabled
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn bz_on() -> i32 {
        static ENABLED: OnceLock<i32> = OnceLock::new();
        *ENABLED.get_or_init(||unsafe {
            let enabled=i32::from(env_mode(c"DM_NVN_BLEND_ZERO")!=0);
            if enabled==0{
                log!("DM_NVN_BLEND_ZERO=0: a non-finite colour with a zero blend weight is blended as Apple's blender does (NaN kept)");
            }
            enabled
        })
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn bz_word_for(
        colors: *const u32,
        map: *const u8,
        enabled: u32,
        blend: *const u64,
    ) -> u32 {
        unsafe {
            if enabled != 0 && bz_on() != 0 {
                feo_pipeline_zero(colors, map, enabled, blend)
            } else {
                0
            }
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn rop_word_for(
        colors: *const u32,
        map: *const u8,
        enabled: u32,
        blend: *const u64,
        logic: i32,
    ) -> u32 {
        unsafe {
            if rop_on() != 0 {
                feo_pipeline_round(colors, map, enabled, blend, logic, rop_f16_need)
            } else {
                0
            }
        }
    }

    // arena_sub_take returns both addresses from the same reservation.
    // No MTLBuffer retain or property lookup is needed for each upload.
    unsafe fn upload<const N: usize>(
        slot: *mut Upload<N>,
        pass: u64,
        words: [u32; N],
        pad: bool,
    ) -> u64 {
        unsafe {
            let state = &mut *slot;
            state.update(pass,words,|bytes|{
                let mut buf=null_mut();
                let size=core::mem::size_of_val(bytes);
                let at=(feo_m3_fragment.take)(if pad{16}else{size},&mut buf);
                if pad{at.cpu.write_bytes(0,16)}
                core::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<u8>(),at.cpu,size);
                if pad && bytes[0]!=0 {
                    static COUNT:AtomicU64=AtomicU64::new(0);
                    let n=COUNT.fetch_add(1,Ordering::Relaxed)+1;
                    if n<=3 || n.is_power_of_two(){
                        log!("blend: a zero source weight on a floating-point target (outputs %#x): a non-finite colour is blended as 0 there, as NVIDIA's blender does (%llu passes or states so far)",bytes[0],n);
                    }
                }
                at.gpu
            })
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_upload_alpha(pass: u64, func: u32, reference: f32) -> u64 {
        unsafe {
            upload(
                feo_m3_fragment.alpha,
                pass,
                [func, reference.to_bits()],
                false,
            )
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_upload_logic(pass: u64, op: u32, colors: *const u32) -> u64 {
        unsafe {
            let mut words = [0; 36];
            words[0] = op;
            feo_pipeline_masks(colors, words.as_mut_ptr().add(4));
            upload(feo_m3_fragment.logic, pass, words, false)
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_upload_blend(pass: u64, zero: u32, round: u32) -> u64 {
        unsafe { upload(feo_m3_fragment.blend, pass, [zero, round], true) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_upload_bias(
        pass: u64,
        depth: *const [f32; 2],
        fmt: u32,
        nvn_fmt: u32,
        offset: *const [f32; 3],
    ) -> u64 {
        unsafe {
            let words = bias_words(depth.as_ref().copied(), fmt, nvn_fmt, *offset);
            upload(feo_m3_fragment.bias, pass, words, false)
        }
    }
    const _: () = {
        assert!(size_of::<Functions>() == 64 && size_of::<ShaderHooks>() == 128);
        assert!(size_of::<Program>() == 112 && core::mem::offset_of!(Program, serial) == 104);
        assert!(size_of::<Programs>() == 19 * 8 && size_of::<Bias>() == 32);
        assert!(size_of::<StageCache>() == 24);
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn values(seed: u64) -> impl Iterator<Item = u64> {
        std::iter::successors(Some(seed), |x| {
            Some(
                x.wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407),
            )
        })
    }

    #[test]
    fn specialization_keys_ignore_disabled_words_and_partition_masks() {
        let mut simple = HashSet::new();
        for i in 0..4096u64 {
            let raw = values(i).nth(3).unwrap();
            let mask = match i % 4 {
                0 => 0,
                1 => u32::MAX,
                2 => 1 << (i / 4 % 32),
                _ => (raw >> 29) as u32,
            };
            let mut expected = raw & 255;
            if raw & 64 != 0 {
                expected += ((raw >> 8) & 65535) << 8
            }
            if raw & 128 != 0 {
                expected += ((raw >> 24) & 16777215) << 24
            }
            expected = if mask == u32::MAX {
                expected | 16
            } else {
                expected & !16
            };
            let key = Key::new(raw, mask);
            assert_eq!(key.is_some(), expected != 0 || mask != 0);
            if let Some(key) = key {
                assert_eq!((key.off, key.mask), (expected, mask));
                assert_eq!(Key::new(expected ^ 16, mask), Some(key));
                if let Some(slot) = key.direct() {
                    assert_eq!(slot as u64, expected);
                    assert!(matches!(mask, 0 | u32::MAX));
                    simple.insert(slot);
                } else {
                    assert!(expected > 63 || (mask != 0 && mask != u32::MAX));
                }
            }
        }
        for off in 1..64 {
            let key = Key::new(off, if off & SB != 0 { u32::MAX } else { 0 }).unwrap();
            simple.insert(key.direct().unwrap());
        }
        assert_eq!(simple.len(), 63);
        assert_eq!(Key::new(16, 0), None);
    }

    #[test]
    fn typed_outputs_key_and_all_function_constants() {
        for bits in values(987).take(4096) {
            let plan = Targets {
                classes: bits as u16 as u32,
                alpha: (bits >> 16 & 1) as i32,
                logic: (bits >> 17 & 1) as i32,
                dual: (bits >> 18 & 1) as i32,
                no_depth: (bits >> 19 & 1) as i32,
                targets: (bits >> 24) as u32,
            }
            .normalize();
            let mut expected = bits & 0xff0f_ffff;
            if bits & (1 << 18) != 0 {
                expected &= !0x2ffff
            }
            if expected & (1 << 17) == 0 {
                expected &= 0xf_ffff
            }
            assert_eq!(plan.key(), expected);
            let mut table = [None; 236];
            plan.constants(|index, value| {
                assert!(table[index].replace(value).is_none());
            });
            assert_eq!(table.into_iter().flatten().count(), 28);
            for n in 0..8 {
                assert_eq!(table[200 + n], Some(expected & (1 << (24 + n)) != 0));
                assert_eq!(table[208 + n], Some(expected & (1 << n) != 0));
                assert_eq!(table[224 + n], Some(expected & (1 << (8 + n)) != 0));
            }
            for n in 0..4 {
                assert_eq!(
                    table[232 + n],
                    Some((expected & (1 << (16 + n)) != 0) ^ (n == 3))
                );
            }
        }
    }

    #[test]
    fn argument_arrays_and_storage_aliases() {
        for case in 0..1024 {
            let mut input = values(case);
            let known = input.next().unwrap() as u32;
            let mut bindings = Vec::new();
            let mut max = None;
            for x in input.take((case % 128) as usize) {
                let count = if x & 1 != 0 { 0 } else { (x >> 40) as u16 };
                let aid = (x >> 22) as u16;
                let last = usize::from(aid) + usize::from(count.saturating_sub(1));
                max = Some(last.max(max.unwrap_or_default()));
                bindings.push(Binding {
                    kind: [1, 6, 6, 6, 16, 28, 33, 38][(x >> 12 & 7) as usize],
                    rw: (x >> 8 & 1) as u8,
                    reg: (x >> 16 & 31) as u16,
                    aid,
                    count,
                    _offset: 0,
                    _types: [0; 2],
                    _tail: [MaybeUninit::uninit(); 16],
                });
            }
            assert_eq!(argument_bytes(&bindings), max.map_or(0, |m| (m + 1) * 8));
            let mut ro = 0;
            let mut wr = 0;
            let indirect = bindings
                .iter()
                .any(|b| b.rw == 1 && [16, 28, 33].contains(&b.kind));
            for reg in 0..16 {
                let mut candidates = bindings
                    .iter()
                    .filter(|b| b.reg == reg && b.kind == 6)
                    .peekable();
                if candidates.peek().is_none() {
                    continue;
                }
                if known & (1 << reg) == 0 && candidates.any(|b| b.rw != 0) {
                    wr |= 1 << reg
                } else if !indirect {
                    ro |= 1 << reg
                }
            }
            assert_eq!(storage_masks(&bindings, known), (ro, wr));
        }
    }

    #[test]
    fn shader_identifiers_are_fixed_width_and_terminated() {
        for value in values(0).take(2048) {
            let expected = format!("{value:016x}\0");
            assert_eq!(key_hex(value.to_be_bytes()).as_slice(), expected.as_bytes());
        }
    }

    #[test]
    fn depth_bias_uploads_preserve_bits_and_pass_lifetimes() {
        let mut cache = Upload {
            gpu: 0,
            pass: 0,
            words: [0; 8],
        };
        let mut next = 0;
        for (i, value) in values(701).take(2048).enumerate() {
            let [near, far] = match i % 7 {
                0 => [0., -0.],
                1 => [1., 0.],
                2 => [f32::from_bits(0x7fc00123), 1.],
                3 => [-2., -2.],
                _ => [(value as u32) as f32 / 1e8, (value >> 32) as f32 / 1e8],
            };
            let viewport = (i % 5 != 0).then_some([near, far]);
            let fmt = if i % 4 == 0 { 250 } else { 252 };
            let guest = 0x30 + (i % 8) as u32;
            let offset = [f32::from_bits(value as u32), 1.2, -0.];
            let words = bias_words(viewport, fmt, guest, offset);
            assert_eq!(words[0], viewport.unwrap_or([0., 1.])[0].to_bits());
            assert_eq!(words[4], 1.2f32.to_bits());
            assert_eq!(words[5], value as u32);
            assert_eq!(words[6], 0x8000_0000);
            assert_eq!(
                words[7],
                match i % 8 {
                    0 | 4 => (1f32 / 65_535.).to_bits(),
                    3 | 5 => (1f32 / 16_777_215.).to_bits(),
                    _ => 0,
                }
            );
            let mut write = |v: &[u32; 8]| {
                assert_eq!(v, &words);
                next += 256;
                next
            };
            let first = cache.update(i as u64, words, &mut write);
            assert_eq!(
                first,
                cache.update(i as u64, words, |_| panic!("redundant upload"))
            );
            assert_eq!(first + 256, cache.update(i as u64 + 1, words, &mut write));
        }
        assert_eq!(next, 2048 * 2 * 256);
    }

    #[test]
    fn upload_distinguishes_nan_payloads_and_signed_zero() {
        let mut cache = Upload {
            gpu: 0,
            pass: 1,
            words: [0; 2],
        };
        for i in 0..512u32 {
            let bits = 0x7fc0_0000 + i / 2;
            let words = [bits, (i & 1) << 31];
            assert_eq!(
                cache.update(1, words, |_| u64::from(i) + 1),
                u64::from(i) + 1
            );
        }
    }
}
