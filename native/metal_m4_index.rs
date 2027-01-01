// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal archive keys, admission, bundle opens and pipeline lookup.
//! The host owns the mutable dictionaries and supplies the autorelease pool.
//! Only successful pipeline construction returns an owned (+1) object.

use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use core::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::atomic::{AtomicI32, AtomicU64, Ordering},
};
use std::{ffi::CString, sync::OnceLock};

#[repr(C)]
struct Digest([u32; 26]);

unsafe extern "C" {
    fn CC_SHA256_Init(ctx: *mut Digest) -> i32;
    fn CC_SHA256_Update(ctx: *mut Digest, data: *const c_void, len: u32) -> i32;
    fn CC_SHA256_Final(out: *mut u8, ctx: *mut Digest) -> i32;
    fn objc_getAssociatedObject(object: Id, key: *const c_void) -> Id;
    fn objc_retain(object: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, object: Id);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
}

// These selectors account for hundreds of reads of a single vertex layout.
// Resolve each once and give objc_msgSend the actual arm64 method ABI.
macro_rules! get {
    ($object:expr, $name:literal; $ty:ty) => {{
        static SEL: OnceLock<usize> = OnceLock::new();
        let selector = *SEL.get_or_init(|| sel_registerName($name.as_ptr()) as usize);
        let invoke: unsafe extern "C" fn(Id, Id) -> $ty =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($object, selector as Id)
    }};
    ($object:expr, $name:literal) => { get!($object, $name; Id) };
}

unsafe fn at(array: Id, index: usize) -> Id {
    static SEL: OnceLock<usize> = OnceLock::new();
    unsafe {
        let selector =
            *SEL.get_or_init(|| sel_registerName(c"objectAtIndexedSubscript:".as_ptr()) as usize);
        let invoke: unsafe extern "C" fn(Id, Id, usize) -> Id =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke(array, selector as Id, index)
    }
}

unsafe fn count(array: Id) -> usize {
    unsafe { get!(array, c"count"; usize) }
}

unsafe fn instance(object: Id, ty: &CStr) -> bool {
    unsafe { send!(object, c"isKindOfClass:", Id => objc_getClass(ty.as_ptr()); bool) }
}

#[repr(C)]
struct Range {
    location: usize,
    length: usize,
}

#[repr(C)]
struct Size {
    width: u64,
    height: u64,
    depth: u64,
}

impl Digest {
    fn begin() -> Self {
        let mut hash = Self([0; 26]);
        unsafe { CC_SHA256_Init(&mut hash) };
        hash
    }

    // DMPSOIX2/3 encode each scalar, including booleans, as one native
    // 64-bit word. Pass adjacent fields together to CommonCrypto.
    fn words(&mut self, words: &[u64]) {
        unsafe { CC_SHA256_Update(self, words.as_ptr().cast(), size_of_val(words) as u32) };
    }

    unsafe fn text(&mut self, value: Id) {
        unsafe {
            let utf8 = get!(value, c"UTF8String"; *const c_char);
            let text = if utf8.is_null() {
                c""
            } else {
                CStr::from_ptr(utf8)
            };
            let len = text.to_bytes().len();
            self.words(&[len as u64]);
            CC_SHA256_Update(self, text.as_ptr().cast(), len as u32);
        }
    }

    fn finish(mut self) -> u64 {
        let mut out = [0u8; 32];
        unsafe { CC_SHA256_Final(out.as_mut_ptr(), &mut self) };
        u64::from_ne_bytes(out[..8].try_into().unwrap()).max(1)
    }
}

type Getter = unsafe extern "C" fn(Id) -> Id;

struct Keys {
    canonical: bool,
    lookup: Getter,
    tag: *const c_void,
    lock: *mut u32,
    cache: *mut Id,
    hash: Digest,
}

impl Keys {
    // Metal includes the address on the first line. Cache the remaining
    // stable, value-based description using immutable keys. Retain hits
    // before unlocking because another worker can evict the entire cache.
    unsafe fn description(&self, values: Id) -> Owned {
        unsafe {
            if values.is_null() {
                return Owned(objc_retain(string(c"(none)")));
            }
            os_unfair_lock_lock(self.lock);
            let found = send!(*self.cache, c"objectForKey:", Id => values; Id);
            let hit = Owned(objc_retain(found));
            os_unfair_lock_unlock(self.lock);
            if !hit.0.is_null() {
                return hit;
            }
            let desc = get!(values, c"description");
            let line = send!(desc, c"rangeOfString:", Id => string(c"\n"); Range);
            let text = if line.location == isize::MAX as usize {
                string(c"?")
            } else {
                send!(desc, c"substringFromIndex:", usize => line.location; Id)
            };
            let key = Owned(get!(values, c"copy"));
            os_unfair_lock_lock(self.lock);
            if (*self.cache).is_null() {
                objc_storeStrong(
                    self.cache,
                    get!(
                        objc_getClass(c"NSMutableDictionary".as_ptr()),
                        c"dictionary"
                    ),
                );
            }
            let cache = *self.cache;
            if count(cache) >= 512 {
                send!(cache, c"removeAllObjects"; ());
            }
            if !key.0.is_null() {
                send!(cache, c"setObject:forKey:", Id => text, Id => key.0; ());
            }
            os_unfair_lock_unlock(self.lock);
            Owned(objc_retain(text))
        }
    }

    unsafe fn constants(&mut self, values: Id) -> Option<()> {
        unsafe {
            if !self.canonical {
                self.hash.words(&[2, get!(values, c"hash"; u64)]);
                let text = self.description(values);
                self.hash.text(text.0);
                return Some(());
            }
            let map = (self.lookup)(values);
            if map.is_null() {
                return None;
            }
            let keys = send!(get!(map, c"allKeys"), c"sortedArrayUsingSelector:", Id => sel_registerName(c"compare:".as_ptr()); Id);
            let len = count(keys);
            self.hash.words(&[3, len as u64]);
            for i in 0..len {
                let index = at(keys, i);
                let entry = send!(map, c"objectForKey:", Id => index; Id);
                if count(entry) != 2 {
                    return None;
                }
                let ty = get!(at(entry,0), c"UTF8String"; *const c_char);
                if ty.is_null() {
                    return None;
                }
                let n = at(entry, 1);
                let (kind, value) = match CStr::from_ptr(ty).to_bytes() {
                    b"ConstantBool" => (1, u64::from(get!(n, c"boolValue"; bool))),
                    b"ConstantInt" => (2, get!(n, c"intValue"; i32) as u64),
                    b"ConstantUInt" => (3, u64::from(get!(n, c"unsignedIntValue"; u32))),
                    _ => return None,
                };
                self.hash
                    .words(&[get!(index,c"unsignedLongLongValue";u64), kind, value]);
            }
        }
        Some(())
    }

    unsafe fn function(&mut self, mut fd: Id) -> Option<()> {
        unsafe {
            while instance(fd, c"MTL4SpecializedFunctionDescriptor") {
                self.constants(get!(fd, c"constantValues"))?;
                self.hash.text(get!(fd, c"specializedName"));
                fd = get!(fd, c"functionDescriptor");
            }
            if fd.is_null() {
                self.hash.words(&[0]);
            } else if instance(fd, c"MTL4LibraryFunctionDescriptor") {
                let library = get!(fd, c"library");
                if library.is_null() {
                    return None;
                }
                let tag = objc_getAssociatedObject(library, self.tag);
                let name = get!(fd, c"name");
                if tag.is_null() || name.is_null() {
                    return None;
                }
                self.hash.words(&[1]);
                self.hash.text(tag);
                self.hash.text(name);
            } else {
                return None;
            }
        }
        Some(())
    }

    unsafe fn layout(&mut self, vertex: Id) {
        self.hash.words(&[u64::from(!vertex.is_null())]);
        if vertex.is_null() {
            return;
        }
        unsafe {
            let attributes = get!(vertex, c"attributes");
            let layouts = get!(vertex, c"layouts");
            for index in 0..31 {
                let a = at(attributes, index);
                let l = at(layouts, index);
                self.hash.words(&[
                    get!(a, c"format"; u64),
                    get!(a, c"offset"; u64),
                    get!(a, c"bufferIndex"; u64),
                    get!(l, c"stride"; u64),
                    get!(l, c"stepFunction"; u64),
                    get!(l, c"stepRate"; u64),
                ]);
            }
        }
    }

    unsafe fn colors(&mut self, descriptor: Id, mesh: bool) {
        unsafe {
            let d = descriptor;
            self.hash.words(&[
                get!(d, c"rasterSampleCount";u64),
                get!(d,c"alphaToCoverageState";u64),
                get!(d,c"alphaToOneState";u64),
                get!(d,c"isRasterizationEnabled";bool) as u64,
                get!(d,c"maxVertexAmplificationCount";u64),
            ]);
            if mesh {
                self.hash.words(&[
                    get!(d,c"supportObjectBinaryLinking";bool) as u64,
                    get!(d,c"supportMeshBinaryLinking";bool) as u64,
                ]);
            } else {
                self.hash.words(&[
                    get!(d,c"inputPrimitiveTopology";u64),
                    get!(d,c"supportVertexBinaryLinking";bool) as u64,
                ]);
            }
            self.hash.words(&[
                get!(d,c"supportFragmentBinaryLinking";bool) as u64,
                get!(d,c"colorAttachmentMappingState";u64),
                get!(d,c"supportIndirectCommandBuffers";u64),
            ]);
            let colors = get!(d, c"colorAttachments");
            for index in 0..8 {
                let a = at(colors, index);
                self.hash.words(&[
                    get!(a,c"pixelFormat";u64),
                    get!(a,c"writeMask";u64),
                    get!(a,c"blendingState";u64),
                    get!(a,c"sourceRGBBlendFactor";u64),
                    get!(a,c"destinationRGBBlendFactor";u64),
                    get!(a,c"rgbBlendOperation";u64),
                    get!(a,c"sourceAlphaBlendFactor";u64),
                    get!(a,c"destinationAlphaBlendFactor";u64),
                    get!(a,c"alphaBlendOperation";u64),
                ]);
            }
        }
    }

    unsafe fn unlinked(link: Id) -> Option<()> {
        unsafe {
            (count(get!(link, c"functionDescriptors")) == 0
                && count(get!(link, c"privateFunctionDescriptors")) == 0
                && count(get!(link, c"groups")) == 0)
                .then_some(())
        }
    }

    unsafe fn key(mut self, d: Id) -> Option<u64> {
        unsafe {
            if instance(d, c"MTL4RenderPipelineDescriptor") {
                self.hash.words(&[b'R' as u64]);
                self.function(get!(d, c"vertexFunctionDescriptor"))?;
                self.function(get!(d, c"fragmentFunctionDescriptor"))?;
                self.layout(get!(d, c"vertexDescriptor"));
                self.colors(d, false);
                Self::unlinked(get!(d, c"vertexStaticLinkingDescriptor"))?;
                Self::unlinked(get!(d, c"fragmentStaticLinkingDescriptor"))?;
            } else if instance(d, c"MTL4MeshRenderPipelineDescriptor") {
                self.hash.words(&[b'M' as u64]);
                self.function(get!(d, c"objectFunctionDescriptor"))?;
                self.function(get!(d, c"meshFunctionDescriptor"))?;
                self.function(get!(d, c"fragmentFunctionDescriptor"))?;
                let object = get!(d,c"requiredThreadsPerObjectThreadgroup";Size);
                let mesh = get!(d,c"requiredThreadsPerMeshThreadgroup";Size);
                self.hash.words(&[
                    get!(d,c"maxTotalThreadsPerObjectThreadgroup";u64),
                    get!(d,c"maxTotalThreadsPerMeshThreadgroup";u64),
                    object.width,
                    object.height,
                    object.depth,
                    mesh.width,
                    mesh.height,
                    mesh.depth,
                    get!(d,c"objectThreadgroupSizeIsMultipleOfThreadExecutionWidth";bool) as u64,
                    get!(d,c"meshThreadgroupSizeIsMultipleOfThreadExecutionWidth";bool) as u64,
                    get!(d,c"payloadMemoryLength";u64),
                    get!(d,c"maxTotalThreadgroupsPerMeshGrid";u64),
                ]);
                self.colors(d, true);
                Self::unlinked(get!(d, c"objectStaticLinkingDescriptor"))?;
                Self::unlinked(get!(d, c"meshStaticLinkingDescriptor"))?;
                Self::unlinked(get!(d, c"fragmentStaticLinkingDescriptor"))?;
            } else if instance(d, c"MTL4ComputePipelineDescriptor") {
                self.hash.words(&[b'C' as u64]);
                self.function(get!(d, c"computeFunctionDescriptor"))?;
                let size = get!(d,c"requiredThreadsPerThreadgroup";Size);
                self.hash.words(&[
                    get!(d,c"threadGroupSizeIsMultipleOfThreadExecutionWidth";bool) as u64,
                    get!(d,c"maxTotalThreadsPerThreadgroup";u64),
                    size.width,
                    size.height,
                    size.depth,
                    get!(d,c"supportBinaryLinking";bool) as u64,
                    get!(d,c"supportIndirectCommandBuffers";u64),
                ]);
                Self::unlinked(get!(d, c"staticLinkingDescriptor"))?;
            } else {
                return None;
            }
            let options = get!(d, c"options");
            self.hash.words(&[
                get!(options,c"shaderValidation";u64),
                get!(options,c"shaderReflection";u64),
            ]);
        }
        Some(self.hash.finish())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_arch_key(
    descriptor: Id,
    canonical: i32,
    lookup: Getter,
    tag: *const c_void,
    lock: *mut u32,
    cache: *mut Id,
) -> u64 {
    let keys = Keys {
        canonical: canonical != 0,
        lookup,
        tag,
        lock,
        cache,
        hash: Digest::begin(),
    };
    unsafe { keys.key(descriptor) }.unwrap_or(0)
}

type Action = unsafe extern "C" fn(Id);
type Predicate = unsafe extern "C" fn(Id) -> i32;
type Prepare = unsafe extern "C" fn(Id, *mut Id) -> i32;

// Use the same relocatable public ivar offsets as the compiler, rather
// than mirroring the Objective-C class layout or looking up names per hit.
macro_rules! field {
    ($object:expr, $name:literal, $ty:ty) => {{
        unsafe extern "C" {
            #[link_name = concat!("OBJC_IVAR_$_", $name)]
            static OFFSET: u32;
        }
        $object.byte_add(OFFSET as usize).cast::<$ty>()
    }};
}

type DescriptorKey = unsafe extern "C" fn(Id) -> u64;

#[repr(C)]
struct Tables {
    host: Id,
    canonical: Id,
    bundle: *const c_void,
    indexed: *const c_void,
    kinds: *const c_void,
    key: DescriptorKey,
    key3: DescriptorKey,
}

unsafe extern "C" {
    #[link_name = "feo_m4_archive_tables"]
    static TABLES: Tables;
    #[link_name = "feo_m4_index_cache"]
    static COMPAT: Compatibility;
    fn feo_arch_find(
        desc: Id,
        current: Id,
        canonical: Id,
        k2: *mut u64,
        k3: *mut u64,
        host_key: DescriptorKey,
        canonical_key: DescriptorKey,
        usable: Predicate,
    ) -> Id;
    fn feo_arch_index(map: Id, keys: Id, archive: Id, replace: i32) -> usize;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_is_bundle(a: Id) -> i32 {
    i32::from(!a.is_null() && !unsafe { objc_getAssociatedObject(a, TABLES.bundle) }.is_null())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_is_indexed(a: Id) -> i32 {
    i32::from(!a.is_null() && !unsafe { objc_getAssociatedObject(a, TABLES.indexed) }.is_null())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_has_kind(a: Id, want: u8) -> i32 {
    if a.is_null() {
        return 1;
    }
    unsafe {
        let tag = objc_getAssociatedObject(a, TABLES.kinds);
        let kinds = get!(tag, c"unsignedCharValue";u8);
        i32::from(kinds == 0 || kinds & want != 0)
    }
}

unsafe extern "C" fn usable(a: Id) -> i32 {
    unsafe {
        let compat = objc_getAssociatedObject(a, COMPAT.tag);
        i32::from(
            compat.is_null()
                || (*field!(compat, "ArchCompat.state", AtomicI32)).load(Ordering::Acquire) >= 0,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_index_find_ex(descriptor: Id, k2: *mut u64, k3: *mut u64) -> Id {
    unsafe {
        feo_arch_find(
            descriptor,
            TABLES.host,
            TABLES.canonical,
            k2,
            k3,
            TABLES.key,
            TABLES.key3,
            usable,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_index_find(descriptor: Id, key: *mut u64) -> Id {
    unsafe {
        let (mut host, mut canonical) = (0, 0);
        let found = arch_index_find_ex(descriptor, &raw mut host, &raw mut canonical);
        if !key.is_null() {
            key.write(if host != 0 { host } else { canonical });
        }
        found
    }
}

#[repr(C)]
struct Lookup {
    prepare: Prepare,
    used: Action,
    died: Action,
    takes: Predicate,
    warm: unsafe extern "C" fn(Id, Id, i32),
    now: unsafe extern "C" fn() -> u64,
    asks: *const AtomicU64,
    hits: [Hits; 3],
}

#[repr(C)]
struct Hits {
    count: *const AtomicU64,
    time: *const AtomicU64,
}

impl Hits {
    unsafe fn record(&self, elapsed: u64) {
        unsafe {
            (*self.count).fetch_add(1, Ordering::Relaxed);
            (*self.time).fetch_add(elapsed, Ordering::Relaxed);
        }
    }
}

const COMPILER: usize = 0;
const UNOPENED: usize = 1;
const DIRECT: usize = 2;

struct Probe<'a> {
    api: &'a Lookup,
    desc: Id,
    compute: bool,
    prepared: Option<bool>,
    keep: [Id; 3],
}

impl Drop for Probe<'_> {
    fn drop(&mut self) {
        // arch_prep_desc writes strong references via objc_storeStrong.
        for item in self.keep {
            if !item.is_null() {
                drop(Owned(item));
            }
        }
    }
}

impl<'a> Probe<'a> {
    fn new(api: &'a Lookup, desc: Id, compute: bool) -> Self {
        Self {
            api,
            desc,
            compute,
            prepared: None,
            keep: [null_mut(); 3],
        }
    }

    unsafe fn eligible(&self, archive: Id) -> bool {
        let kind = if self.compute { 2 } else { 1 };
        unsafe { arch_has_kind(archive, kind) != 0 }
    }

    unsafe fn direct(&mut self, archive: Id, accounted: bool) -> Id {
        unsafe {
            // Resolve functions only once, after filtering incompatible
            // stages. Metal can abort if its internal resolution fails.
            if !*self
                .prepared
                .get_or_insert_with(|| (self.api.prepare)(self.desc, self.keep.as_mut_ptr()) != 0)
            {
                return null_mut();
            }
            if accounted {
                (*self.api.asks).fetch_add(1, Ordering::Relaxed);
            }
            let pipeline = if self.compute {
                send!(archive, c"newComputePipelineStateWithDescriptor:error:", Id => self.desc, *mut Id => null_mut(); Id)
            } else {
                send!(archive, c"newRenderPipelineStateWithDescriptor:error:", Id => self.desc, *mut Id => null_mut(); Id)
            };
            if accounted && !pipeline.is_null() {
                (self.api.used)(archive);
            }
            pipeline
        }
    }

    unsafe fn compiler(&self, compiler: Id, archive: Id) -> Id {
        unsafe {
            let options = Owned(get!(
                objc_getClass(c"MTL4CompilerTaskOptions".as_ptr()),
                c"new"
            ));
            let list =
                send!(objc_getClass(c"NSArray".as_ptr()), c"arrayWithObject:", Id => archive; Id);
            send!(options.0, c"setLookupArchives:", Id => list; ());
            let mut error = null_mut();
            let pipeline = if self.compute {
                send!(compiler, c"newComputePipelineStateWithDescriptor:compilerTaskOptions:error:",
                    Id => self.desc, Id => options.0, *mut Id => &raw mut error; Id)
            } else {
                send!(compiler, c"newRenderPipelineStateWithDescriptor:compilerTaskOptions:error:",
                    Id => self.desc, Id => options.0, *mut Id => &raw mut error; Id)
            };
            if pipeline.is_null() {
                (self.api.died)(error);
            } else {
                (*self.api.asks).fetch_add(1, Ordering::Relaxed);
                (self.api.used)(archive);
            }
            pipeline
        }
    }

    unsafe fn indexed(&mut self, archive: Id, compiler: Id, offline: bool) -> Id {
        let api = self.api;
        unsafe {
            let owner = Owned(objc_retain(objc_getAssociatedObject(archive, COMPAT.tag)));
            let compat = owner.0;
            let status =
                (!compat.is_null()).then(|| &*field!(compat, "ArchCompat.state", AtomicI32));
            let state = status.map_or(0, |s| s.load(Ordering::Acquire));
            if state < 0 {
                return null_mut();
            }
            let mut bucket = DIRECT;
            if state == 1 && !compiler.is_null() && *field!(compat, "ArchCompat.no_fast", i32) == 0
            {
                // A cold conversion can block for seconds on a large archive.
                // Let the queue convert it and probe directly in the meantime.
                if !offline
                    && (*field!(compat, "ArchCompat.opened", AtomicI32)).load(Ordering::Acquire)
                        == 0
                {
                    bucket = UNOPENED;
                    (api.warm)(archive, compat, 1);
                } else {
                    let how = arch_fast_begin(compat);
                    if how != 0 {
                        let start = (api.now)();
                        let pipeline = self.compiler(compiler, archive);
                        let dt = (api.now)().wrapping_sub(start);
                        arch_fast_end(compat, how, i32::from(!pipeline.is_null()));
                        if !pipeline.is_null() {
                            api.hits[COMPILER].record(dt);
                            return pipeline;
                        }
                    }
                }
            }
            let start = (api.now)();
            let pipeline = self.direct(archive, true);
            let dt = (api.now)().wrapping_sub(start);
            if !pipeline.is_null() {
                api.hits[bucket].record(dt);
            }
            if state == 0
                && let Some(word) = status
            {
                if !pipeline.is_null() {
                    arch_compat_mark_ok(compat);
                } else if self.prepared == Some(true) {
                    let _ = word.compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire);
                }
            }
            pipeline
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_arch_lookup(
    api: &Lookup,
    descriptor: Id,
    named: Id,
    pairs: Id,
    runs: Id,
    compiler: Id,
    offline: i32,
    from_run: *mut i32,
    from_bundle: *mut i32,
) -> Id {
    unsafe {
        if let Some(out) = from_run.as_mut() {
            *out = 0;
        }
        if let Some(out) = from_bundle.as_mut() {
            *out = 0;
        }
        let mut probe = Probe::new(
            api,
            descriptor,
            instance(descriptor, c"MTL4ComputePipelineDescriptor"),
        );
        if !named.is_null() {
            let pipeline = probe.indexed(named, compiler, offline != 0);
            if !pipeline.is_null() {
                if let Some(out) = from_run.as_mut() {
                    *out = (api.takes)(named);
                }
                if let Some(out) = from_bundle.as_mut() {
                    *out = arch_is_bundle(named);
                }
            }
            return pipeline;
        }
        for (archives, flag, source) in [
            (pairs, from_bundle, arch_is_bundle as Predicate),
            (runs, from_run, api.takes),
        ] {
            for i in 0..count(archives) {
                let a = at(archives, i);
                if !probe.eligible(a) {
                    continue;
                }
                let start = (api.now)();
                let pipeline = probe.direct(a, true);
                if !pipeline.is_null() {
                    api.hits[DIRECT].record((api.now)().wrapping_sub(start));
                    if let Some(out) = flag.as_mut() {
                        *out = source(a);
                    }
                    return pipeline;
                }
                if probe.prepared == Some(false) {
                    return null_mut();
                }
            }
        }
        null_mut()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_bundle_probe(
    api: &Lookup,
    descriptor: Id,
    archives: Id,
    compute: i32,
    unindexed_only: i32,
) -> Id {
    let mut probe = Probe::new(api, descriptor, compute != 0);
    unsafe {
        for i in 0..count(archives) {
            let a = at(archives, i);
            if unindexed_only != 0 && arch_is_indexed(a) != 0 || !probe.eligible(a) {
                continue;
            }
            let pipeline = probe.direct(a, false);
            if !pipeline.is_null() || probe.prepared == Some(false) {
                return pipeline;
            }
        }
    }
    null_mut()
}
type Log = unsafe extern "C" fn(*const c_char);

fn report(log: Log, message: String) {
    if let Ok(message) = CString::new(message) {
        unsafe { log(message.as_ptr()) }
    }
}

unsafe fn text(value: Id) -> String {
    unsafe {
        let bytes = get!(value, c"UTF8String"; *const c_char);
        if bytes.is_null() {
            return String::new();
        }
        CStr::from_ptr(bytes).to_string_lossy().into_owned()
    }
}

unsafe fn child(directory: Id, name: Id) -> Id {
    unsafe { send!(directory,c"stringByAppendingPathComponent:",Id=>name;Id) }
}

unsafe fn manager() -> Id {
    unsafe { get!(objc_getClass(c"NSFileManager".as_ptr()), c"defaultManager") }
}

unsafe fn file_size(path: Id) -> u64 {
    unsafe {
        let attrs =
            send!(manager(),c"attributesOfItemAtPath:error:",Id=>path,*mut Id=>null_mut();Id);
        get!(attrs,c"fileSize";u64)
    }
}

unsafe fn mutable_array(capacity: usize) -> Id {
    unsafe {
        send!(objc_getClass(c"NSMutableArray".as_ptr()),c"arrayWithCapacity:", usize=>capacity;Id)
    }
}

#[repr(C)]
struct Batch {
    archives: Id,
    indexes: Id,
    errors: Id,
}

type Open = unsafe extern "C" fn(Id, *mut Id) -> Id;
// Existing native/metal_archive.rs entry points. Batch owns the results
// through the host's pool. dispatch_apply_f opens all parts concurrently and
// returns them in the numeric order of the snapshot.
unsafe extern "C" {
    fn arch_keys_path(path: Id) -> Id;
    fn arch_keys_read_ver(path: Id, complete: *mut i32, version: *mut i32) -> Id;
    fn arch_part_number(name: Id, prefix: Id, index: *mut i64, total: *mut i64) -> i32;
    fn feo_arch_batch(directory: Id, files: Id, mode: i32, open: Open) -> Batch;
}

#[repr(C)]
struct Bundle {
    open: Open,
    now: unsafe extern "C" fn() -> u64,
    log: Log,
    device: *const Id,
    tool: *const i32,
    archives: *mut Id,
    directory: *mut Id,
    whole: *mut i32,
    warmed: *mut Id,
    warm_count: *mut usize,
    room: unsafe extern "C" fn(*mut u64, *mut u64) -> i32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Plan {
    bundle: Id,
    parts: Id,
    prewarm: Id,
    run: Id,
}

unsafe extern "C" {
    #[link_name = "feo_m4_archive_boot"]
    static BOOT: Bundle;
    fn objc_autorelease(object: Id) -> Id;
    fn feo_arch_plan(directory: Id, gpu: Id, device: Id, tool: i32) -> Plan;
    fn feo_arch_budget(directory: Id, device: Id, plan: Plan, adopt: i32, out: *mut Budget) -> i32;
}

impl Plan {
    unsafe fn from_host(plan: Id) -> Self {
        unsafe {
            Self {
                bundle: *field!(plan, "ArchPlan.bundle", Id),
                parts: *field!(plan, "ArchPlan.parts", Id),
                prewarm: *field!(plan, "ArchPlan.prewarm", Id),
                run: *field!(plan, "ArchPlan.run", Id),
            }
        }
    }
}

// Take exactly one snapshot before admission. Files another process adds
// later are intentionally invisible to both the budget and this open.
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_plan(device: Id) -> Id {
    unsafe {
        let path = getenv(c"DM_PSO_BUNDLE".as_ptr());
        let (mut dir, mut gpu) = (null_mut(), null_mut());
        if !path.is_null() && *path != 0 && CStr::from_ptr(path) != c"off" {
            dir = string(CStr::from_ptr(path));
            let dev = *BOOT.device;
            if send!(dev,c"respondsToSelector:",Id=>sel_registerName(c"architecture".as_ptr());bool)
            {
                gpu = get!(get!(dev, c"architecture"), c"name");
            }
        }
        let snapshot = feo_arch_plan(dir, gpu, device, *BOOT.tool);
        let plan = get!(objc_getClass(c"ArchPlan".as_ptr()), c"new");
        objc_storeStrong(field!(plan, "ArchPlan.dir", Id), dir);
        objc_storeStrong(field!(plan, "ArchPlan.gpu", Id), gpu);
        objc_storeStrong(field!(plan, "ArchPlan.bundle", Id), snapshot.bundle);
        objc_storeStrong(field!(plan, "ArchPlan.parts", Id), snapshot.parts);
        objc_storeStrong(field!(plan, "ArchPlan.prewarm", Id), snapshot.prewarm);
        objc_storeStrong(field!(plan, "ArchPlan.run", Id), snapshot.run);
        objc_autorelease(plan)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_admit(plan: Id, device: Id) -> i32 {
    unsafe {
        let mut budget = Budget::default();
        let dir = *field!(plan, "ArchPlan.dir", Id);
        if feo_arch_budget(dir, device, Plan::from_host(plan), 0, &raw mut budget) == 0 {
            return 0;
        }
        admit(&budget, BOOT.room, BOOT.log)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_bundle_open(list: Id, plan: Id) {
    unsafe {
        objc_storeStrong(BOOT.archives, null_mut());
        objc_storeStrong(BOOT.directory, null_mut());
        crate::metal_helpers::nvn_hm_clear(TABLES.canonical.cast(), None);
        let dir = *field!(plan, "ArchPlan.dir", Id);
        let gpu = *field!(plan, "ArchPlan.gpu", Id);
        let snapshot = Plan::from_host(plan);
        let archives = open_bundle(
            &BOOT,
            list,
            dir,
            gpu,
            snapshot.bundle,
            snapshot.parts,
            &mut *BOOT.whole,
        );
        objc_storeStrong(BOOT.archives, archives);
        if !archives.is_null() {
            objc_storeStrong(BOOT.directory, dir);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_bundle_open_prewarm(list: Id, plan: Id) {
    unsafe {
        let names = *field!(plan, "ArchPlan.prewarm", Id);
        if count(names) == 0 {
            return;
        }
        let dir = *field!(plan, "ArchPlan.dir", Id);
        let archives = open_prewarm(&BOOT, list, dir, names);
        objc_storeStrong(BOOT.warmed, archives);
        *BOOT.warm_count = count(archives);
    }
}

unsafe fn index_bundle_file(archive: Id, name: Id, size: u64, keys: Id, table: Id) -> usize {
    unsafe {
        arch_compat_attach(archive, append(string(c"bundle:"), name), size, 0);
        feo_arch_index(table, keys, archive, 0)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_bundle_index(
    archive: Id,
    name: Id,
    size: u64,
    keys: Id,
    version: i32,
) -> usize {
    unsafe {
        let yes = send!(objc_getClass(c"NSNumber".as_ptr()),c"numberWithBool:",bool=>true;Id);
        objc_setAssociatedObject(archive, TABLES.bundle, yes, 1);
        if keys.is_null() {
            return 0;
        }
        objc_setAssociatedObject(archive, TABLES.indexed, yes, 1);
        let table = if version == 3 {
            TABLES.canonical
        } else {
            TABLES.host
        };
        index_bundle_file(archive, name, size, keys, table)
    }
}

#[derive(Default)]
struct Parts {
    expected: Option<i64>,
    seen: std::collections::HashSet<i64>,
    invalid: bool,
}

impl Parts {
    fn accept(&mut self, index: i64, total: i64) -> bool {
        if index < 1
            || total < 2
            || index > total
            || self.expected.is_some_and(|n| n != total)
            || !self.seen.insert(index)
        {
            self.invalid = true;
            return false;
        }
        self.expected = Some(total);
        true
    }

    fn complete(&self) -> bool {
        // Uniqueness and bounds are checked on insertion. Never allocate
        // storage proportional to a part count parsed from a filename.
        !self.invalid && self.expected == Some(self.seen.len() as i64)
    }
}

const BUNDLE: &str = "pipeline archive bundled with the app";
const ON_DEVICE: &str = "the bases are built on the device";
const MIB: f64 = 1_048_576.0;

impl Bundle {
    fn log(&self, message: String) {
        report(self.log, format!("{BUNDLE}: {message}"));
    }

    fn error(&self, message: String) {
        report(self.log, format!("[RED] {BUNDLE}: {message}"));
    }

    unsafe fn cannot_open(&self, path: Id, error: Id) {
        unsafe {
            self.log(format!("this system cannot open {} ({}; made for another system version, or an OS update changed the GPU compiler): {ON_DEVICE}",
                text(path), text(get!(error,c"localizedDescription"))));
        }
    }

    unsafe fn elapsed(&self, start: u64) -> f64 {
        unsafe { (self.now)().wrapping_sub(start) as f64 / 1e6 }
    }

    unsafe fn missing(&self, dir: Id, gpu: Id) {
        unsafe {
            let files =
                send!(manager(),c"contentsOfDirectoryAtPath:error:",Id=>dir,*mut Id=>null_mut();Id);
            let suffix = string(c".mtl4a");
            let mut names = Vec::new();
            for i in 0..count(files) {
                let file = at(files, i);
                if send!(file,c"hasSuffix:",Id=>suffix;bool) {
                    names.push(text(file));
                }
            }
            let have = if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            };
            let gpu = if gpu.is_null() {
                "architecture unknown".to_owned()
            } else {
                text(gpu)
            };
            self.log(format!(
                "none for this GPU ({gpu}; {} has {have}): {ON_DEVICE}",
                text(dir)
            ));
        }
    }

    unsafe fn publish_one(
        &self,
        list: Id,
        archive: Id,
        path: Id,
        bytes: u64,
        keys: Id,
        version: i32,
    ) -> (usize, bool, bool) {
        unsafe {
            let nkeys = arch_bundle_index(
                archive,
                get!(path, c"lastPathComponent"),
                bytes,
                keys,
                version,
            );
            let render = arch_has_kind(archive, 1) != 0;
            let indexed = arch_is_indexed(archive) != 0;
            if render && !indexed {
                send!(list,c"addObject:",Id=>archive;());
            }
            (nkeys, render, indexed)
        }
    }

    unsafe fn single(&self, list: Id, path: Id, start: u64) -> Id {
        unsafe {
            let mut error = null_mut();
            let archive = (self.open)(path, &raw mut error);
            if archive.is_null() {
                if error.is_null() {
                    self.error(format!(
                        "{} is not a pipeline archive: {ON_DEVICE}",
                        text(path)
                    ));
                } else {
                    self.cannot_open(path, error);
                }
                return null_mut();
            }
            let mut complete = 0;
            let mut version = 0;
            let keys =
                arch_keys_read_ver(arch_keys_path(path), &raw mut complete, &raw mut version);
            let bytes = file_size(path);
            let (nkeys, render, indexed) = self.publish_one(
                list,
                archive,
                path,
                bytes,
                if complete != 0 { keys } else { null_mut() },
                version,
            );
            let kind = if render { "" } else { " (compute only)" };
            let index = if indexed {
                format!(", indexed {nkeys} pipelines")
            } else {
                String::new()
            };
            self.log(format!(
                "{}, {:.1} MB{kind}{index}, opened in {:.1} ms",
                text(path),
                bytes as f64 / MIB,
                self.elapsed(start)
            ));
            send!(objc_getClass(c"NSArray".as_ptr()),c"arrayWithObject:",Id=>archive;Id)
        }
    }

    unsafe fn part_paths(&self, dir: Id, gpu: Id, names: Id) -> (Id, bool) {
        unsafe {
            let prefix = send!(gpu, c"stringByAppendingString:",Id=>string(c"-part-");Id);
            let paths = mutable_array(count(names));
            let mut parts = Parts::default();
            for i in 0..count(names) {
                let name = at(names, i);
                let mut index = 0;
                let mut total = 0;
                if arch_part_number(name, prefix, &raw mut index, &raw mut total) == 0
                    || !parts.accept(index, total)
                {
                    parts.invalid = true;
                    self.error(format!("{} does not fit the others' numbering", text(name)));
                    continue;
                }
                send!(paths, c"addObject:",Id=>child(dir,name);());
            }
            if let Some(expected) = parts.expected
                && parts.seen.len() != expected as usize
            {
                self.error(format!(
                    "{} of its {expected} files are here",
                    parts.seen.len()
                ));
            }
            (paths, parts.complete())
        }
    }

    unsafe fn parts(&self, list: Id, paths: Id, start: u64) -> Id {
        unsafe {
            let len = count(paths);
            let batch = feo_arch_batch(null_mut(), paths, 1, self.open);
            let empty = get!(objc_getClass(c"NSNull".as_ptr()), c"null");
            let all = mutable_array(len);
            let mut first: Id = null_mut();
            let mut metal_errors = true;
            let (mut bytes, mut render, mut indexed, mut keys) = (0u64, 0usize, 0usize, 0usize);
            for i in 0..len {
                let archive = at(batch.archives, i);
                if archive == empty {
                    metal_errors &= at(batch.errors, i) != empty;
                    continue;
                }
                let path = at(paths, i);
                if first.is_null() {
                    first = path;
                }
                send!(all,c"addObject:",Id=>archive;());
                let size = file_size(path);
                let index = at(batch.indexes, i);
                let (data, version) = if index == empty {
                    (null_mut(), 0)
                } else {
                    indexed += 1;
                    (at(index, 0), get!(at(index, 1),c"intValue";i32))
                };
                let (nkeys, has_render, _) =
                    self.publish_one(list, archive, path, size, data, version);
                render += usize::from(has_render);
                keys = keys.wrapping_add(nkeys);
                bytes = bytes.wrapping_add(size);
            }
            let n = count(all);
            if n == 0 && metal_errors {
                self.cannot_open(at(paths, 0), at(batch.errors, 0));
                return null_mut();
            }
            for i in 0..len {
                if at(batch.archives, i) != empty {
                    continue;
                }
                let error = at(batch.errors, i);
                let why = if error == empty {
                    "not a pipeline archive".to_owned()
                } else {
                    text(get!(error, c"localizedDescription"))
                };
                self.error(format!("part {} not usable ({why})", text(at(paths, i))));
            }
            if n == 0 {
                return null_mut();
            }
            let mut name = text(first);
            if n > 1 {
                name += &format!(" and {} more file{}", n - 1, if n > 2 { "s" } else { "" });
            }
            let mut summary = format!("{name}, {:.1} MB", bytes as f64 / MIB);
            if render == 0 {
                summary += " (compute only)";
            } else if render < n {
                summary += &format!(" ({render} with render bases)");
            }
            if indexed != 0 {
                summary += &format!(", {indexed} indexed ({keys} pipelines)");
            }
            self.log(format!(
                "{summary}, opened in {:.1} ms",
                self.elapsed(start)
            ));
            all
        }
    }
}

unsafe fn open_bundle(
    api: &Bundle,
    list: Id,
    dir: Id,
    gpu: Id,
    single: Id,
    parts: Id,
    whole: &mut i32,
) -> Id {
    *whole = 1;
    if dir.is_null() {
        return null_mut();
    }
    unsafe {
        let present = !single.is_null() && send!(manager(),c"fileExistsAtPath:",Id=>single;bool);
        if count(parts) == 0 {
            if present {
                return api.single(list, single, (api.now)());
            }
            api.missing(dir, gpu);
            return null_mut();
        }
        let start = (api.now)();
        if present {
            api.error(format!(
                "{} sits beside {} part files",
                text(single),
                count(parts)
            ));
        }
        let (paths, valid) = api.part_paths(dir, gpu, parts);
        if count(paths) == 0 {
            api.log(format!(
                "no usable part files for {}: {ON_DEVICE}",
                text(gpu)
            ));
            return null_mut();
        }
        let archives = api.parts(list, paths, start);
        if !archives.is_null() {
            *whole = i32::from(valid && !present && count(archives) == count(paths));
        }
        archives
    }
}

unsafe fn open_prewarm(api: &Bundle, list: Id, dir: Id, names: Id) -> Id {
    unsafe {
        let len = count(names);
        let start = (api.now)();
        let all = mutable_array(len);
        let batch = feo_arch_batch(dir, names, 2, api.open);
        let empty = get!(objc_getClass(c"NSNull".as_ptr()), c"null");
        let (mut bytes, mut plain, mut indexed, mut keys) = (0u64, 0usize, 0usize, 0usize);
        for i in 0..len {
            let name = at(names, i);
            let path = child(dir, name);
            let archive = at(batch.archives, i);
            if archive == empty {
                let error = at(batch.errors, i);
                let why = if error == empty {
                    "not a pipeline archive".to_owned()
                } else {
                    text(error)
                };
                report(
                    api.log,
                    format!(
                        "[RED] prewarm archive bundled with the app: {} not usable ({why}): its bases are built on the device",
                        text(path)
                    ),
                );
                continue;
            }
            let size = file_size(path);
            bytes = bytes.wrapping_add(size);
            let index = at(batch.indexes, i);
            if index == empty {
                send!(list,c"insertObject:atIndex:",Id=>archive,usize=>plain;());
                plain += 1;
            } else {
                indexed += 1;
                keys =
                    keys.wrapping_add(index_bundle_file(archive, name, size, index, TABLES.host));
            }
            send!(all,c"addObject:",Id=>archive;());
        }
        report(
            api.log,
            format!(
                "prewarm archive bundled with the app: {} of {len} files, {indexed} with an index of {keys} bases, {:.1} MB, opened in {:.1} ms",
                count(all),
                bytes as f64 / MIB,
                api.elapsed(start)
            ),
        );
        all
    }
}
// Keep the VM callbacks injectable. Only top-level ranges are occupied
// here, including entire submaps whose interior holes cannot be allocated.
type TaskInfo = unsafe extern "C" fn(u32, i32, *mut i32, *mut u32) -> i32;
type Region = unsafe extern "C" fn(u32, *mut u64, *mut u64, *mut u32, *mut i32, *mut u32) -> i32;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_vm_room(
    free: &mut u64,
    largest: &mut u64,
    task: u32,
    info: TaskInfo,
    region: Region,
    task_words: u32,
    region_words: u32,
) -> i32 {
    let mut vm = [0u64; 64];
    let mut words = task_words;
    if unsafe { info(task, 22, vm.as_mut_ptr().cast(), &raw mut words) } != 0 || words < 42 {
        return 0;
    }
    let [mut end, high] = [vm[19], vm[20]];
    if high <= end {
        return 0;
    }
    *free = 0;
    *largest = 0;
    while end < high {
        let mut range = [0u64; 16];
        let mut depth = 0;
        let mut address = end;
        let mut size = 0;
        words = region_words;
        let status = unsafe {
            region(
                task,
                &raw mut address,
                &raw mut size,
                &raw mut depth,
                range.as_mut_ptr().cast(),
                &raw mut words,
            )
        };
        if status == 1 {
            break;
        }
        if status != 0 || size == 0 {
            return 0;
        }
        let Some(next) = address.checked_add(size) else {
            return 0;
        };
        let gap = address.min(high).saturating_sub(end);
        *free += gap;
        *largest = (*largest).max(gap);
        if next <= end {
            return 0;
        }
        end = next.min(high);
    }
    *free += high - end;
    *largest = (*largest).max(high - end);
    1
}

#[derive(Default)]
#[repr(C)]
struct Budget {
    bytes: u64,
    skipped_bytes: u64,
    files: u32,
    skipped: u32,
}

unsafe fn admit(
    budget: &Budget,
    room: unsafe extern "C" fn(*mut u64, *mut u64) -> i32,
    log: Log,
) -> i32 {
    const FALLBACK: &str = "pipelines through the MTLDevice, no archives, prebuild or captures";
    // Require one contiguous gap with 2 GiB left over for the compiler,
    // shader caches and further shared allocations, even on an empty run.
    const RESERVE: u64 = 2 << 30;
    let (mut free, mut largest) = (0, 0);
    if unsafe { room(&raw mut free, &raw mut largest) } == 0 {
        report(
            log,
            format!("archive admission: cannot read the address-space map: {FALLBACK}"),
        );
        return 0;
    }
    let ok = largest
        .checked_sub(budget.bytes)
        .is_some_and(|space| space >= RESERVE);
    let suffix = if ok { "Metal 4" } else { FALLBACK };
    let skipped = if budget.skipped == 0 {
        String::new()
    } else {
        format!(
            " ({} incompatible with this OS, {:.1} MiB, skipped)",
            budget.skipped,
            budget.skipped_bytes as f64 / MIB
        )
    };
    report(
        log,
        format!(
            "archive admission: {} files, {:.1} MiB{skipped}; free address space {:.1} MiB, largest gap {:.1} MiB, runtime reserve {:.1} MiB: {suffix}",
            budget.files,
            budget.bytes as f64 / MIB,
            free as f64 / MIB,
            largest as f64 / MIB,
            RESERVE as f64 / MIB
        ),
    );
    i32::from(ok)
}

unsafe extern "C" {
    fn getenv(name: *const c_char) -> *mut c_char;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_pipeline_enabled(log: Log) -> i32 {
    // Metal frame capture cannot record specializations from base pipelines.
    // The manager's answer is fixed for the lifetime of this process.
    static ENABLED: OnceLock<bool> = OnceLock::new();
    i32::from(*ENABLED.get_or_init(|| unsafe {
        let value = getenv(c"DM_PSO_MTL4".as_ptr());
        if !value.is_null() && CStr::from_ptr(value) == c"0" {
            log(c"DM_PSO_MTL4=0: render pipelines are built through the MTLDevice (no bases, no pipeline archive)".as_ptr());
            return false;
        }
        let capture = get!(objc_getClass(c"MTLCaptureManager".as_ptr()), c"sharedCaptureManager");
        let trace = send!(capture,c"supportsDestination:",isize=>2;bool);
        let tools = send!(capture,c"supportsDestination:",isize=>1;bool);
        if trace || tools {
            let source = if tools { "Xcode" } else { "MTL_CAPTURE_ENABLED" };
            report(log,format!("render pipelines through the MTLDevice: Metal may capture GPU frames in this run ({source})"));
            return false;
        }
        true
    }))
}
unsafe extern "C" {
    fn sysctlbyname(
        name: *const c_char,
        buffer: Id,
        size: *mut usize,
        new: Id,
        new_size: usize,
    ) -> i32;
    fn access(path: *const c_char, mode: i32) -> i32;
    fn rename(old: *const c_char, new: *const c_char) -> i32;
    fn unlink(path: *const c_char) -> i32;
    fn time(now: *mut i64) -> i64;
    fn localtime_r(now: *const i64, out: Id) -> Id;
    fn strftime(out: *mut c_char, len: usize, format: *const c_char, local: *const c_void)
    -> usize;
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn pthread_rwlock_tryrdlock(lock: Id) -> i32;
    fn pthread_rwlock_wrlock(lock: Id) -> i32;
    fn pthread_rwlock_unlock(lock: Id) -> i32;
    fn feo_arch_lines(path: Id, header: Id) -> Id;
    fn feo_arch_save(directory: Id, header: Id, keys: Id);
}

unsafe fn path_bytes(path: Id) -> *const c_char {
    unsafe { get!(path,c"fileSystemRepresentation";*const c_char) }
}

unsafe fn append(base: Id, suffix: Id) -> Id {
    unsafe { send!(base, c"stringByAppendingString:", Id=>suffix;Id) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_os_build() -> Id {
    let mut buffer = [0 as c_char; 65];
    let mut size = buffer.len() - 1;
    unsafe {
        sysctlbyname(
            c"kern.osversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            null_mut(),
            0,
        );
        let build = string(CStr::from_ptr(buffer.as_ptr()));
        append(append(string(c"os\t"), build), string(c"\n"))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compact_stamp() -> Id {
    unsafe { append(arch_os_build(), string(c"capture\toriginal-functions-v1\n")) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_trim_stamp() -> Id {
    unsafe { append(arch_os_build(), string(c"trim\tzero-bytes-v1\n")) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_mark_left(marker: Id, stamp: Id) -> i32 {
    unsafe {
        let existing = send!(objc_getClass(c"NSString".as_ptr()), c"stringWithContentsOfFile:encoding:error:",
            Id=>marker, usize=>4, *mut Id=>null_mut(); Id);
        if send!(existing,c"isEqualToString:",Id=>stamp;bool) {
            return 1;
        }
        if !existing.is_null() {
            unlink(path_bytes(marker));
        }
    }
    0
}

// Leave markers from earlier crashes intact on shutdown. Only markers
// created by this run are removed when Metal finishes or the host quits.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_archive_mark(
    marker: Id,
    trim: i32,
    on: i32,
    lock: *mut u32,
    mine: *mut i32,
    off: *mut i32,
) {
    unsafe {
        os_unfair_lock_lock(lock);
        if on > 0 && *off == 0 {
            let stamp = if trim == 0 {
                arch_compact_stamp()
            } else {
                arch_trim_stamp()
            };
            send!(stamp,c"writeToFile:atomically:encoding:error:",Id=>marker,bool=>true,usize=>4,*mut Id=>null_mut();bool);
            *mine = 1;
        } else if on <= 0 && *mine != 0 {
            unlink(path_bytes(marker));
            *mine = 0;
        }
        if on < 0 {
            *off = 1;
        }
        os_unfair_lock_unlock(lock);
    }
}

unsafe fn obsolete_directory(archive: Id) -> Id {
    unsafe {
        let path = getenv(c"DM_OBSOLETE".as_ptr());
        if path.is_null() || *path == 0 {
            return null_mut();
        }
        let now = time(null_mut());
        let mut tm = [0u64; 8];
        let mut date = [0 as c_char; 32];
        localtime_r(&raw const now, tm.as_mut_ptr().cast());
        strftime(
            date.as_mut_ptr(),
            date.len(),
            c"%Y-%m-%d %H%M%S ".as_ptr(),
            tm.as_ptr().cast(),
        );
        let mut name = get!(archive, c"lastPathComponent");
        if name.is_null() {
            name = string(c"pso_archive");
        }
        let folder = append(string(CStr::from_ptr(date.as_ptr())), name);
        child(string(CStr::from_ptr(path)), folder)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_retire(
    path: Id,
    archive: Id,
    lock: *mut u32,
    initialized: *mut i32,
    directory: *mut Id,
) -> i32 {
    unsafe {
        os_unfair_lock_lock(lock);
        if *initialized == 0 {
            *initialized = 1;
            objc_storeStrong(directory, obsolete_directory(archive));
        }
        let dir = Owned(objc_retain(*directory));
        os_unfair_lock_unlock(lock);
        let mut ok = true;
        for item in [path, arch_keys_path(path)] {
            let src = path_bytes(item);
            if access(src, 0) != 0 {
                continue;
            }
            if !dir.0.is_null()
                && send!(manager(),c"createDirectoryAtPath:withIntermediateDirectories:attributes:error:",
                Id=>dir.0, bool=>true, Id=>null_mut(), *mut Id=>null_mut();bool)
            {
                let new = child(dir.0, get!(item, c"lastPathComponent"));
                if rename(src, path_bytes(new)) == 0 {
                    continue;
                }
            }
            if unlink(src) != 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::NotFound
            {
                ok = false;
            }
        }
        i32::from(ok)
    }
}

// The first compiler-assisted hit reopens the file by path. Do not wait
// for a writer: direct lookup still works while the file is being moved.
// Once the driver publishes "opened", the path stops being necessary.
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_fast_begin(compat: Id) -> i32 {
    unsafe {
        if *field!(compat, "ArchCompat.no_fast", i32) != 0 {
            return 0;
        }
        if (*field!(compat, "ArchCompat.opened", AtomicI32)).load(Ordering::Acquire) != 0 {
            return 1;
        }
        let lock = field!(compat, "ArchCompat.path", c_void);
        if pthread_rwlock_tryrdlock(lock) != 0 {
            return 0;
        }
        if *field!(compat, "ArchCompat.gone", i32) == 0 {
            return 2;
        }
        pthread_rwlock_unlock(lock);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_fast_end(compat: Id, how: i32, ok: i32) {
    if how == 2 {
        unsafe {
            if ok != 0 {
                (*field!(compat, "ArchCompat.opened", AtomicI32)).store(1, Ordering::Release);
            }
            pthread_rwlock_unlock(field!(compat, "ArchCompat.path", c_void));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_path_gone(archive: Id) {
    if archive.is_null() {
        return;
    }
    unsafe {
        let owner = Owned(objc_retain(objc_getAssociatedObject(archive, COMPAT.tag)));
        let compat = owner.0;
        if compat.is_null() {
            return;
        }
        let lock = field!(compat, "ArchCompat.path", c_void);
        pthread_rwlock_wrlock(lock);
        *field!(compat, "ArchCompat.gone", i32) = 1;
        pthread_rwlock_unlock(lock);
    }
}

#[repr(C)]
struct Compatibility {
    lock: *mut u32,
    io: Id,
    directory: *mut Id,
    entries: *mut Id,
    dirty: *mut i32,
    header: unsafe extern "C" fn() -> Id,
    current: *const Id,
    tag: *const c_void,
}

impl Compatibility {
    unsafe fn same(&self, dir: Id) -> bool {
        unsafe { send!(*self.directory, c"isEqualToString:",Id=>dir;bool) }
    }

    unsafe fn reset(&self, dir: Id, entries: Id) {
        unsafe {
            objc_storeStrong(self.directory, dir);
            objc_storeStrong(self.entries, entries);
            *self.dirty = 0;
        }
    }

    unsafe fn update(&self, key: Id, remember: bool) -> bool {
        unsafe {
            if send!(*self.entries,c"containsObject:", Id=>key;bool) {
                return true;
            }
            if remember {
                send!(*self.entries, c"addObject:",Id=>key;());
                *self.dirty = 1;
            }
            remember
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compat_path() -> Id {
    unsafe { child(*COMPAT.current, string(c"arch_compat.tsv")) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compat_load() {
    unsafe {
        let cache = &COMPAT;
        os_unfair_lock_lock(cache.lock);
        cache.reset(
            *cache.current,
            feo_arch_lines(arch_compat_path(), (cache.header)()),
        );
        os_unfair_lock_unlock(cache.lock);
    }
}

unsafe fn compatibility_key(name: Id, size: u64) -> Id {
    if name.is_null() {
        return null_mut();
    }
    let suffix = CString::new(format!("\t{size}")).unwrap();
    unsafe { append(name, string(&suffix)) }
}

unsafe fn compatibility_check(key: Id, trusted: i32) -> i32 {
    unsafe {
        let cache = &COMPAT;
        os_unfair_lock_lock(cache.lock);
        let dir = *cache.current;
        if !dir.is_null() && !cache.same(dir) {
            cache.reset(dir, get!(objc_getClass(c"NSMutableSet".as_ptr()), c"set"));
        }
        let mut ok = trusted != 0;
        if !key.is_null() && (!ok || !dir.is_null()) {
            ok = cache.update(key, ok);
        }
        os_unfair_lock_unlock(cache.lock);
        i32::from(ok)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compat_note(name: Id, size: u64) {
    unsafe {
        if !name.is_null() && !(*COMPAT.current).is_null() {
            compatibility_check(compatibility_key(name, size), 1);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compat_attach(archive: Id, name: Id, size: u64, trusted: i32) {
    if archive.is_null() {
        return;
    }
    unsafe {
        let key = compatibility_key(name, size);
        let verified = compatibility_check(key, trusted);
        let compat = Owned(get!(objc_getClass(c"ArchCompat".as_ptr()), c"new"));
        objc_storeStrong(field!(compat.0, "ArchCompat.key", Id), key);
        *field!(compat.0, "ArchCompat.no_fast", i32) = i32::from(size >= 1u64 << 32);
        (*field!(compat.0, "ArchCompat.state", AtomicI32)).store(verified, Ordering::Release);
        objc_setAssociatedObject(archive, COMPAT.tag, compat.0, 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compat_mark_ok(compat: Id) {
    if compat.is_null() {
        return;
    }
    unsafe {
        let cache = &COMPAT;
        let state = &*field!(compat, "ArchCompat.state", AtomicI32);
        if state.swap(1, Ordering::AcqRel) == 1 {
            return;
        }
        let key = *field!(compat, "ArchCompat.key", Id);
        if key.is_null() || (*cache.current).is_null() {
            return;
        }
        os_unfair_lock_lock(cache.lock);
        let dir = *cache.current;
        if cache.same(dir) {
            cache.update(key, true);
        }
        os_unfair_lock_unlock(cache.lock);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compat_save() {
    unsafe {
        let cache = &COMPAT;
        if (*cache.current).is_null() {
            return;
        }
        // Serialize writes, releasing the dictionary lock before disk I/O.
        pthread_mutex_lock(cache.io);
        os_unfair_lock_lock(cache.lock);
        let dir = *cache.current;
        let snapshot = if *cache.dirty != 0 && cache.same(dir) {
            let keys = get!(*cache.entries, c"allObjects");
            let sorted = send!(keys,c"sortedArrayUsingSelector:",Id=>sel_registerName(c"compare:".as_ptr());Id);
            *cache.dirty = 0;
            Some((
                Owned(objc_retain(*cache.directory)),
                Owned(objc_retain(sorted)),
            ))
        } else {
            None
        };
        os_unfair_lock_unlock(cache.lock);
        if let Some((directory, keys)) = snapshot {
            feo_arch_save(directory.0, (cache.header)(), keys.0);
        }
        pthread_mutex_unlock(cache.io);
    }
}
#[repr(C)]
struct Reads {
    offsets: [u64; 64],
    lengths: [u64; 64],
    n: i32,
    kinds: u8,
    bad_os: u8,
    platform: u32,
    minimum: u32,
}

#[repr(C)]
struct Version {
    major: isize,
    minor: isize,
    patch: isize,
}

unsafe extern "C" {
    fn arch_file_size(path: Id, reads: *mut Reads) -> u64;
    fn feo_arch_prefetch(path: Id, reads: *const Reads);
    fn objc_setAssociatedObject(obj: Id, key: *const c_void, value: Id, policy: usize);
    static NSLocalizedDescriptionKey: Id;
}

impl Reads {
    unsafe fn error(&self) -> Id {
        unsafe {
            let info = get!(objc_getClass(c"NSProcessInfo".as_ptr()), c"processInfo");
            let os = get!(info,c"operatingSystemVersion";Version);
            let platform = match self.platform {
                2 => "iOS",
                1 => "macOS",
                _ => "platform",
            };
            let min = self.minimum;
            let msg = CString::new(format!("deployment target {platform} {}.{}.{} in archive is not compatible with current OS {}.{}.{}",
                min >> 16, (min >> 8) & 255, min & 255, os.major, os.minor, os.patch)).unwrap();
            let user = send!(objc_getClass(c"NSDictionary".as_ptr()), c"dictionaryWithObject:forKey:",
                Id=>string(&msg), Id=>NSLocalizedDescriptionKey; Id);
            send!(objc_getClass(c"NSError".as_ptr()), c"errorWithDomain:code:userInfo:",
                Id=>string(c"dm.nvn.pso"), isize=>1, Id=>user; Id)
        }
    }
}

// Both admission and open use the validated file plan. Do not prefetch
// OS-incompatible archives. Metal's constructor reads the AIR payload on
// one thread, so use the existing parallel, bounded mmap read-ahead first.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_archive_open(
    device: Id,
    path: Id,
    error: *mut Id,
    tag: *const c_void,
) -> Id {
    unsafe {
        let mut reads: Reads = core::mem::zeroed();
        if arch_file_size(path, &raw mut reads) == 0 {
            return null_mut();
        }
        if reads.bad_os != 0 {
            if !error.is_null() {
                error.write(reads.error());
            }
            return null_mut();
        }
        feo_arch_prefetch(path, &raw const reads);
        let url = send!(objc_getClass(c"NSURL".as_ptr()),c"fileURLWithPath:",Id=>path;Id);
        let archive = send!(device,c"newArchiveWithURL:error:", Id=>url, *mut Id=>error;Id);
        if !archive.is_null() && reads.kinds != 0 {
            let kinds = send!(objc_getClass(c"NSNumber".as_ptr()), c"numberWithUnsignedChar:", u8=>reads.kinds;Id);
            objc_setAssociatedObject(archive, tag, kinds, 1);
        }
        archive
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_prewarm_script(serializer: Id, path: Id, log: Log) {
    unsafe {
        let mut error = null_mut();
        let data =
            send!(serializer,c"serializeAsPipelinesScriptWithError:",*mut Id=>&raw mut error;Id);
        let stem = get!(path, c"stringByDeletingPathExtension");
        let script = send!(stem,c"stringByAppendingPathExtension:",Id=>string(c"mtl4-json");Id);
        if data.is_null()
            || script.is_null()
            || !send!(data,c"writeToFile:atomically:",Id=>script,bool=>true;bool)
        {
            let name = text(get!(path, c"lastPathComponent"));
            let why = if error.is_null() {
                "not written".to_owned()
            } else {
                text(get!(error, c"localizedDescription"))
            };
            report(
                log,
                format!(
                    "[RED] pipeline prebuild: no pipelines script for {name} ({why}): other GPUs build these pipelines on their first start"
                ),
            );
        }
    }
}

const SPARSE: usize = 219;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_sparse_off(fd: Id, lookup: Getter) -> i32 {
    unsafe {
        if !instance(fd, c"MTL4SpecializedFunctionDescriptor") {
            return 0;
        }
        let map = lookup(get!(fd, c"constantValues"));
        let index = send!(objc_getClass(c"NSNumber".as_ptr()), c"numberWithUnsignedInteger:", usize=>SPARSE;Id);
        let entry = send!(map,c"objectForKey:",Id=>index;Id);
        i32::from(
            count(entry) == 2
                && send!(at(entry,0),c"isEqualToString:",Id=>string(c"ConstantBool");bool)
                && get!(at(entry,1),c"boolValue";bool),
        )
    }
}

// Preserve all unrelated constants on the alternate descriptor. Its
// canonical map must survive Metal copying the constant-values object.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_clear_sparse(
    fd: Id,
    lookup: Getter,
    tag: *const c_void,
    set: unsafe extern "C" fn(Id, usize, bool),
    specialize: unsafe extern "C" fn(Id, Id) -> Id,
) -> Id {
    unsafe {
        if feo_m4_sparse_off(fd, lookup) == 0 {
            return fd;
        }
        let original = get!(fd, c"constantValues");
        let values = Owned(get!(original, c"copy"));
        if values.0.is_null() {
            return fd;
        }
        let map = lookup(original);
        if count(map) != 0 {
            let copy = Owned(get!(map, c"mutableCopy"));
            objc_setAssociatedObject(values.0, tag, copy.0, 1);
        }
        set(values.0, SPARSE, false);
        specialize(get!(fd, c"functionDescriptor"), values.0)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_sparse_lookup(
    descriptor: Id,
    plain: i32,
    from_run: *mut i32,
    from_bundle: *mut i32,
    fallback_used: *mut Id,
    lookup: unsafe extern "C" fn(Id, i32, *mut i32, *mut i32) -> Id,
    fallback: Getter,
) -> Id {
    unsafe {
        if !fallback_used.is_null() {
            fallback_used.write(null_mut());
        }
        let hit = lookup(descriptor, plain, from_run, from_bundle);
        if !hit.is_null() {
            return hit;
        }
        let other = fallback(descriptor);
        if other.is_null() {
            return null_mut();
        }
        let hit = lookup(other, plain, from_run, from_bundle);
        if !hit.is_null() && !fallback_used.is_null() {
            fallback_used.write(other);
        }
        hit
    }
}

const _: () = {
    assert!(size_of::<Reads>() == 1040);
    assert!(core::mem::offset_of!(Reads, kinds) == 1028);
    assert!(core::mem::offset_of!(Reads, platform) == 1032);
    assert!(size_of::<Batch>() == 24);
    assert!(size_of::<Budget>() == 24);
    assert!(size_of::<Compatibility>() == 64);
    assert!(size_of::<Tables>() == 56);
    assert!(size_of::<Lookup>() == 104);
    assert!(size_of::<Bundle>() == 88);
    assert!(size_of::<Plan>() == 32);
};
