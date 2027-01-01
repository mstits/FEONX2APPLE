// SPDX-License-Identifier: MIT
//! Check the NVN builder, texture and view entry points against the pin.
//! The host uses the Rust layout code. The reference uses nvn_tex.c.
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
mod nvn_compare;
#[path = "../nvn_texture.rs"]
mod nvn_texture;

use layout::{TexDesc, TexLayout};
use nvn_compare::{Device, Object, Random, api};
use std::{
    cell::{Cell, RefCell},
    ffi::c_char,
    fmt::Debug,
    mem::offset_of,
    ptr::{null, null_mut},
};

type Builder = Object<128>;
type Texture = Object<192>;
type View = Object<40>;
const STENCIL8: i32 = 0x31;
const DEPTH24: i32 = 0x33;
const ZCULL_SUPPORT_STENCIL: i32 = 0x400;

#[repr(C)]
#[derive(Clone, Copy)]
struct Pool {
    magic: u32,
    flags: u32,
    mem: *mut u8,
    size: u64,
    mapping: [u8; 12],
    asked: u8,
    reserved: [u8; 219],
}

// Mirror only the fields used to build a texture from a completed builder.
// Layout, offsets and storage classes are independently computed by the pin.
#[repr(C)]
struct BuilderFields {
    dev: *mut Device,
    d: TexDesc,
    pool: *mut Pool,
    off: isize,
    package: [u8; 24],
    mode: u8,
    swz: u16,
}
#[repr(C)]
struct TextureFields {
    magic: u32,
    d: TexDesc,
    has_layout: u8,
    mode: u8,
    swz: u16,
    storage: TexLayout,
    mem: *mut u8,
    pool: *mut Pool,
    off: isize,
    layout: [u8; 8],
    serial: u64,
}
const _: () = {
    assert!(size_of::<Pool>() == 256 && offset_of!(Pool, asked) == 36);
    assert!(size_of::<BuilderFields>() == 96 && offset_of!(BuilderFields, swz) == 90);
    assert!(size_of::<TextureFields>() == 128 && offset_of!(TextureFields, swz) == 46);
    assert!(offset_of!(TextureFields, pool) == 96 && offset_of!(TextureFields, serial) == 120);
};

impl Builder {
    fn fields(&self) -> &BuilderFields {
        // Called only after initialization on a full, eight-byte aligned object.
        unsafe { &*self.0.as_ptr().cast() }
    }
}

impl Texture {
    fn fields(&mut self) -> &mut TextureFields {
        // No reference is formed for the deliberately unaligned compact tests.
        unsafe { &mut *self.0.as_mut_ptr().cast() }
    }
}

unsafe extern "C" {
    fn ref_layout(desc: *const TexDesc, layout: *mut TexLayout);
}

api! {
    "nvnTexture";
    BuilderSetDefaults(*mut Builder);
    BuilderSetDevice(*mut Builder, *mut Device);
    BuilderSetFlags(*mut Builder, i32);
    BuilderSetTarget(*mut Builder, i32);
    BuilderSetFormat(*mut Builder, i32);
    BuilderSetWidth(*mut Builder, i32);
    BuilderSetHeight(*mut Builder, i32);
    BuilderSetDepth(*mut Builder, i32);
    BuilderSetSize1D(*mut Builder, i32);
    BuilderSetSize2D(*mut Builder, i32, i32);
    BuilderSetSize3D(*mut Builder, i32, i32, i32);
    BuilderSetLevels(*mut Builder, i32);
    BuilderSetSamples(*mut Builder, i32);
    BuilderSetStride(*mut Builder, isize);
    BuilderSetStorage(*mut Builder, *mut Pool, isize);
    BuilderSetDepthStencilMode(*mut Builder, i32);
    BuilderSetSwizzle(*mut Builder, i32, i32, i32, i32);
    BuilderSetGLTextureName(*mut Builder, u32);
    BuilderSetPackagedTextureData(*mut Builder, *const u8);
    BuilderSetPackagedTextureLayout(*mut Builder, *const [u8; 8]);
    BuilderGetDevice(*const Builder) -> *mut Device;
    BuilderGetFlags(*const Builder) -> i32;
    BuilderGetTarget(*const Builder) -> i32;
    BuilderGetFormat(*const Builder) -> i32;
    BuilderGetWidth(*const Builder) -> i32;
    BuilderGetHeight(*const Builder) -> i32;
    BuilderGetDepth(*const Builder) -> i32;
    BuilderGetLevels(*const Builder) -> i32;
    BuilderGetSamples(*const Builder) -> i32;
    BuilderGetStride(*const Builder) -> isize;
    BuilderGetDepthStencilMode(*const Builder) -> i32;
    BuilderGetSwizzle(*const Builder, *mut i32, *mut i32, *mut i32, *mut i32);
    BuilderGetGLTextureName(*const Builder) -> u32;
    BuilderGetPackagedTextureData(*const Builder) -> *const u8;
    BuilderGetMemoryPool(*const Builder) -> *mut Pool;
    BuilderGetMemoryOffset(*const Builder) -> isize;
    BuilderGetStorageSize(*const Builder) -> usize;
    BuilderGetStorageAlignment(*const Builder) -> usize;
    BuilderGetRawStorageClass(*const Builder) -> i32;
    BuilderGetStorageClass(*const Builder) -> i32;
    BuilderGetZCullStorageSize(*const Builder) -> usize;
    BuilderGetViewOffset(*const Builder, *const View) -> isize;
    BuilderGetSparseTileLayout(*const Builder, *mut [u32; 8]);
    SetDebugLabel(*mut Texture, *const c_char);
    GetFlags(*const Texture) -> i32;
    GetTarget(*const Texture) -> i32;
    GetFormat(*const Texture) -> i32;
    GetDepthStencilMode(*const Texture) -> i32;
    GetWidth(*const Texture) -> i32;
    GetHeight(*const Texture) -> i32;
    GetDepth(*const Texture) -> i32;
    GetLevels(*const Texture) -> i32;
    GetSamples(*const Texture) -> i32;
    GetStride(*const Texture) -> isize;
    GetMemoryOffset(*const Texture) -> isize;
    GetMemoryPool(*const Texture) -> *mut Pool;
    GetZCullStorageSize(*const Texture) -> usize;
    GetStorageSize(*const Texture) -> i32;
    GetRawStorageClass(*const Texture) -> i32;
    GetStorageClass(*const Texture) -> i32;
    GetViewOffset(*const Texture, *const View) -> isize;
    GetSparseTileLayout(*const Texture, *mut [u32; 8]);
    GetSwizzle(*const Texture, *mut i32, *mut i32, *mut i32, *mut i32);
    GetTextureAddress(*const Texture) -> u64;
    Compare(*const Texture, *const Texture) -> u8;
    ViewSetDefaults(*mut View);
    ViewSetLevels(*mut View, i32, i32);
    ViewSetLayers(*mut View, i32, i32);
    ViewSetFormat(*mut View, i32);
    ViewSetTarget(*mut View, i32);
    ViewSetSwizzle(*mut View, i32, i32, i32, i32);
    ViewSetDepthStencilMode(*mut View, i32);
    ViewGetTarget(*const View, *mut i32) -> u8;
    ViewGetFormat(*const View, *mut i32) -> u8;
    ViewGetDepthStencilMode(*const View, *mut i32) -> u8;
    ViewGetLevels(*const View, *mut i32, *mut i32) -> u8;
    ViewGetLayers(*const View, *mut i32, *mut i32) -> u8;
    ViewGetSwizzle(*const View, *mut i32, *mut i32, *mut i32, *mut i32) -> u8;
    ViewCompare(*const View, *const View) -> u8;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Trace {
    pool: *const Pool,
    mem: *const u8,
    size: u64,
    steps: u8,
}

thread_local! {
    static OUNCE: Cell<i32> = const { Cell::new(0) };
    static TRACE: Cell<Trace> = Cell::default();
    static LOGS: RefCell<[Vec<[u8; 384]>; 2]> = const { RefCell::new([Vec::new(), Vec::new()]) };
}

#[unsafe(no_mangle)]
extern "C" fn dm_sdk_ounce() -> i32 {
    OUNCE.get()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_log(host: i32, line: *const [u8; 384], length: i32) {
    assert!((0..384).contains(&length));
    LOGS.with_borrow_mut(|logs| {
        let lines = &mut logs[host as usize];
        assert!(lines.len() < 64);
        lines.push(unsafe { *line });
    });
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_vpool_taken(pool: *const Pool) {
    assert!(!pool.is_null());
    assert_eq!(TRACE.get().steps, 0);
    TRACE.set(Trace {
        pool,
        steps: 1,
        ..Trace::default()
    });
}

#[unsafe(no_mangle)]
extern "C" fn mtl_pool_addressed(mem: *const u8, size: u64) {
    let trace = TRACE.get();
    assert_eq!(trace.steps, 1);
    // The preceding callback records the current builder's live pool.
    assert_eq!(unsafe { (*trace.pool).asked }, 1);
    TRACE.set(Trace {
        mem,
        size,
        steps: 2,
        ..trace
    });
}

#[unsafe(no_mangle)]
extern "C" fn mtl_vtouch_add(mem: *const u8, size: u64) {
    let trace = TRACE.get();
    assert_eq!((trace.steps, trace.mem, trace.size), (2, mem, size));
    TRACE.set(Trace { steps: 3, ..trace });
}

struct Pair<T> {
    pinned: T,
    host: T,
}

type Channels<T, R> = unsafe extern "C" fn(*const T, *mut i32, *mut i32, *mut i32, *mut i32) -> R;
type Sparse<T> = unsafe extern "C" fn(*const T, *mut [u32; 8]);

impl<T: Copy> Pair<T> {
    fn new(object: T) -> Self {
        Self {
            pinned: object,
            host: object,
        }
    }

    fn swizzle<R: Debug + Eq>(&self, mask: u32, original: Channels<T, R>, port: Channels<T, R>) {
        let read = |get: Channels<T, R>, obj: &T| {
            let mut values = [61, 62, 63, 64];
            let [r, g, b, a] = std::array::from_fn(|i| {
                if mask & (1 << i) != 0 {
                    &raw mut values[i]
                } else {
                    null_mut()
                }
            });
            (unsafe { get(obj, r, g, b, a) }, values)
        };
        assert_eq!(read(original, &self.pinned), read(port, &self.host));
    }

    fn sparse(&self, original: Sparse<T>, port: Sparse<T>) {
        let mut x = [0xcdcd_cdcd; 8];
        let mut y = [0xabab_abab; 8];
        unsafe {
            original(&self.pinned, &mut x);
            port(&self.host, &mut y);
        }
        assert_eq!(x, y);
    }
}

macro_rules! set {
    ($pair:ident, $name:ident $(, $arg:expr)*) => {{
        unsafe {
            pinned::$name(&mut $pair.pinned $(, $arg)*);
            host::$name(&mut $pair.host $(, $arg)*);
        }
        assert_eq!($pair.pinned, $pair.host, stringify!($name));
    }};
}

macro_rules! get {
    ($pair:ident, $name:ident $(, $arg:expr)*) => {
        assert_eq!(unsafe { pinned::$name(&$pair.pinned $(, $arg)*) },
                   unsafe { host::$name(&$pair.host $(, $arg)*) }, stringify!($name))
    };
}

fn view(i: u32, rng: &mut Random) -> View {
    let mask = i >> 6;
    let mut v = Pair::new(Object([0xd9; 40]));
    set!(v, ViewSetDefaults);
    let selector = rng.next() as i32;
    let n = rng.next() as i32;
    let base = (rng.next() as i32 & 15) | 0x100;
    if i & 1 != 0 {
        set!(v, ViewSetLevels, base, n);
    }
    if i & 2 != 0 {
        set!(v, ViewSetLayers, selector, n);
    }
    if i & 4 != 0 {
        set!(v, ViewSetFormat, selector);
    }
    if i & 8 != 0 {
        set!(v, ViewSetTarget, n);
    }
    if i & 16 != 0 {
        set!(v, ViewSetSwizzle, selector, n, -1, base);
    }
    if i & 32 != 0 {
        set!(v, ViewSetDepthStencilMode, 3);
        set!(v, ViewSetDepthStencilMode, selector);
    }

    let mut left = [-1; 4];
    let mut right = left;
    unsafe {
        let a = left.as_mut_ptr();
        let b = right.as_mut_ptr();
        assert_eq!(
            pinned::ViewGetLevels(&v.pinned, a, a.add(1)),
            host::ViewGetLevels(&v.host, b, b.add(1))
        );
        assert_eq!(
            pinned::ViewGetLayers(&v.pinned, a.add(2), a.add(3)),
            host::ViewGetLayers(&v.host, b.add(2), b.add(3))
        );
    }
    assert_eq!(left, right);

    type Selector = unsafe extern "C" fn(*const View, *mut i32) -> u8;
    let selector = |original: Selector, port: Selector, init: i32, present: bool| {
        let (mut a, mut b) = (init, init);
        unsafe {
            let x = original(&v.pinned, if present { &mut a } else { null_mut() });
            let y = port(&v.host, if present { &mut b } else { null_mut() });
            assert_eq!((x, a), (y, b));
        }
    };
    selector(pinned::ViewGetTarget, host::ViewGetTarget, 18, true);
    selector(pinned::ViewGetFormat, host::ViewGetFormat, 8, mask & 1 != 0);
    selector(
        pinned::ViewGetDepthStencilMode,
        host::ViewGetDepthStencilMode,
        6,
        mask & 2 != 0,
    );
    v.swizzle(mask, pinned::ViewGetSwizzle, host::ViewGetSwizzle);
    get!(v, ViewCompare, &v.pinned);
    // Every presence flag, overridden field, unset value and reserved bit.
    for bit in 0..128 {
        let mut other = v.pinned;
        other.0[bit / 8] ^= 1 << (bit % 8);
        get!(v, ViewCompare, &other);
    }
    assert_eq!(v.pinned, v.host);
    v.host
}

fn address(t: &Texture, pool: *mut Pool) {
    // Both implementations must see exactly the same pool, including its
    // preexisting asked flag. Capture both the return value and callback order.
    unsafe {
        let before = pool.read();
        TRACE.set(Trace::default());
        let expected = pinned::GetTextureAddress(t);
        let trace = TRACE.take();
        let asked = (*pool).asked;
        pool.write(before);
        assert_eq!(host::GetTextureAddress(t), expected);
        assert_eq!(TRACE.take(), trace);
        assert_eq!((*pool).asked, asked);
    }
}

fn texture(i: u32, builder: &BuilderFields, view: &View, pool: *mut Pool) {
    let mut object = Object([0; 192]);
    let t = object.fields();
    t.d = builder.d;
    t.d.gob_order = OUNCE.get() as u16;
    t.pool = builder.pool;
    t.off = builder.off;
    t.mem = unsafe { (*pool).mem };
    t.swz = builder.swz;
    t.mode = builder.mode & 3;
    unsafe { ref_layout(&t.d, &mut t.storage) };
    if i.is_multiple_of(7) {
        t.storage.size = 0;
    }
    if i.is_multiple_of(19) {
        t.storage.layer_size = u64::MAX - u64::from(i);
    }
    let mut tex = Pair::new(object);
    set!(tex, SetDebugLabel, c"synthetic".as_ptr());
    get!(tex, GetFlags);
    get!(tex, GetTarget);
    get!(tex, GetFormat);
    get!(tex, GetDepthStencilMode);
    get!(tex, GetWidth);
    get!(tex, GetHeight);
    get!(tex, GetDepth);
    get!(tex, GetLevels);
    get!(tex, GetSamples);
    get!(tex, GetStride);
    get!(tex, GetMemoryOffset);
    get!(tex, GetMemoryPool);
    get!(tex, GetZCullStorageSize);
    get!(tex, GetStorageSize);
    get!(tex, GetRawStorageClass);
    get!(tex, GetStorageClass);
    get!(tex, GetViewOffset, view);
    get!(tex, GetViewOffset, null());
    tex.sparse(pinned::GetSparseTileLayout, host::GetSparseTileLayout);
    tex.swizzle(i >> 6, pinned::GetSwizzle, host::GetSwizzle);
    get!(tex, Compare, &tex.pinned);
    let mut other = tex.pinned;
    other.fields().serial += 1;
    other.fields().mode ^= 2;
    get!(tex, Compare, &other);
    other.fields().mode |= 1;
    other.fields().swz = 2 | 3 << 3 | 4 << 6 | 5 << 9;
    get!(tex, Compare, &other);
    other.fields().swz ^= 8;
    get!(tex, Compare, &other);
    other = tex.pinned;
    let fields = other.fields();
    fields.mem = fields.mem.wrapping_add(1);
    get!(tex, Compare, &other);
    for k in 0..size_of::<TexDesc>() {
        other = tex.pinned;
        other.0[offset_of!(TextureFields, d) + k] ^= 1;
        get!(tex, Compare, &other);
    }
    assert_eq!(tex.pinned, tex.host);
    tex.pinned.fields().off = (i % 32) as isize;
    address(&tex.pinned, pool);
}

fn builder(i: u32, view: &View, rng: &mut Random) {
    static DEVICE: Device = Object([0; 0x3000]);
    let mut bytes = [0u8; 64];
    let mut memory = Pool {
        magic: 0,
        flags: 1 << (rng.next() % 3),
        mem: bytes.as_mut_ptr(),
        size: bytes.len() as u64,
        mapping: [0; 12],
        asked: u8::from(i.is_multiple_of(13)),
        reserved: [0; 219],
    };
    let pool = &raw mut memory;
    let device = if i & 1 != 0 {
        null_mut()
    } else {
        (&raw const DEVICE).cast_mut()
    };
    let mut obj = Pair::new(Object([0x5b; 128]));
    set!(obj, BuilderSetDevice, device);
    set!(obj, BuilderSetDefaults);
    get!(obj, BuilderGetDevice);
    let mask = i >> 6;
    obj.swizzle(mask, pinned::BuilderGetSwizzle, host::BuilderGetSwizzle);
    let [a, b, c, d] = std::array::from_fn(|_| rng.next() as i32);
    set!(obj, BuilderSetSize3D, a, b, c);
    set!(obj, BuilderSetSize1D, d);
    set!(obj, BuilderSetSize2D, c, a);
    set!(obj, BuilderSetWidth, a);
    set!(obj, BuilderSetHeight, b);
    set!(obj, BuilderSetDepth, c);
    get!(obj, BuilderGetWidth);
    get!(obj, BuilderGetHeight);
    get!(obj, BuilderGetDepth);
    set!(obj, BuilderSetFormat, DEPTH24);
    get!(obj, BuilderGetZCullStorageSize);
    set!(obj, BuilderSetGLTextureName, a as u32);
    get!(obj, BuilderGetGLTextureName);
    set!(obj, BuilderSetStride, a as isize * 100_000);
    get!(obj, BuilderGetStride);
    let storage = if i.is_multiple_of(17) {
        null_mut()
    } else {
        pool
    };
    set!(obj, BuilderSetStorage, storage, b as isize * 793);
    get!(obj, BuilderGetMemoryPool);
    get!(obj, BuilderGetMemoryOffset);
    let data = if i & 1 != 0 {
        memory.mem.cast_const()
    } else {
        null()
    };
    set!(obj, BuilderSetPackagedTextureData, data);
    get!(obj, BuilderGetPackagedTextureData);
    let mut packed = std::array::from_fn(|_| (rng.next() >> 16) as u8);
    set!(obj, BuilderSetPackagedTextureLayout, &packed);
    packed[0] &= 0x33;
    packed[1] &= 0xf3;
    let packaged = if i.is_multiple_of(3) { &packed } else { null() };
    set!(obj, BuilderSetPackagedTextureLayout, packaged);

    const FLAGS: [i32; 12] = [
        0, 4, 8, 0x10, 0x20, 0x40, 0x44, 0x200, 0x400, 0x2000, 0x2200, 0x428,
    ];
    let flags = FLAGS[(rng.next() % 12) as usize];
    let samples = [0, 1, 2, 4, 8][(rng.next() % 5) as usize];
    let target = (rng.next() % 11) as i32;
    let mut format = (i % 163) as i32;
    if (0x9d..0xa2).contains(&format) {
        format = STENCIL8 + (i % 6) as i32;
    }
    if i.is_multiple_of(79) {
        format = STENCIL8;
    }
    if i.is_multiple_of(97) {
        format = -1;
    }
    let levels = (rng.next() % 13) as i32;
    let w = (rng.next() % 4097) as i32;
    let h = (rng.next() % 2065) as i32;
    let depth = (rng.next() % 65) as i32;
    set!(obj, BuilderSetFlags, flags);
    set!(obj, BuilderSetTarget, target);
    set!(obj, BuilderSetFormat, format);
    set!(obj, BuilderSetSize3D, w, h, depth);
    set!(obj, BuilderSetSamples, samples);
    set!(obj, BuilderSetLevels, levels);
    set!(
        obj,
        BuilderSetStride,
        if i & 1 != 0 { 0 } else { i as isize * 128 }
    );
    set!(obj, BuilderSetDepthStencilMode, 1);
    if !i.is_multiple_of(3) {
        set!(obj, BuilderSetDepthStencilMode, a);
    }
    if i % 4 == 1 {
        set!(obj, BuilderSetSwizzle, 2, 3, 4, 5);
    }
    if i % 4 >= 2 {
        set!(obj, BuilderSetSwizzle, a, b, c, d);
    }
    get!(obj, BuilderGetFlags);
    get!(obj, BuilderGetTarget);
    get!(obj, BuilderGetFormat);
    get!(obj, BuilderGetDepthStencilMode);
    get!(obj, BuilderGetSamples);
    get!(obj, BuilderGetLevels);
    get!(obj, BuilderGetStride);
    get!(obj, BuilderGetStorageSize);
    get!(obj, BuilderGetStorageAlignment);
    get!(obj, BuilderGetStorageClass);
    get!(obj, BuilderGetRawStorageClass);
    get!(obj, BuilderGetZCullStorageSize);
    get!(obj, BuilderGetViewOffset, view);
    get!(obj, BuilderGetViewOffset, null());
    obj.sparse(
        pinned::BuilderGetSparseTileLayout,
        host::BuilderGetSparseTileLayout,
    );
    obj.swizzle(mask, pinned::BuilderGetSwizzle, host::BuilderGetSwizzle);
    assert_eq!(obj.pinned, obj.host);
    texture(i, obj.host.fields(), view, pool);
    set!(obj, BuilderSetDefaults);
    get!(obj, BuilderGetDevice);
}

// New SDKs expose only the live object prefix. Exercise all offsets into an
// eight-byte word without ever creating a Rust reference to unaligned storage.
// Only the host receives a compact pointer. The pin sees full aligned objects.
fn compact_objects(i: u32) {
    let skip = 1 + (i % 8) as usize;
    let mut original: Builder = Object([0; 128]);
    let mut bytes = Object([0x6c; 8 + size_of::<BuilderFields>() + 8]);
    let w = (i % 96) as i32;
    let h = 96 - w;
    let z = (i % 9) as i32;
    let format = STENCIL8 + (i % 6) as i32;
    let flags = if i.is_multiple_of(5) {
        ZCULL_SUPPORT_STENCIL
    } else {
        0
    };
    unsafe {
        let b = bytes.0.as_mut_ptr().add(skip).cast();
        host::BuilderSetDevice(b, null_mut());
        host::BuilderSetDefaults(b);
        pinned::BuilderSetDefaults(&mut original);
        pinned::BuilderSetFlags(&mut original, flags);
        host::BuilderSetFlags(b, flags);
        pinned::BuilderSetFormat(&mut original, format);
        host::BuilderSetFormat(b, format);
        pinned::BuilderSetSize3D(&mut original, w, h, z);
        host::BuilderSetSize3D(b, w, h, z);
        let size = size_of::<BuilderFields>();
        assert_eq!(bytes.0[skip..skip + size], original.0[..size]);
        let expected = pinned::BuilderGetZCullStorageSize(&original);
        assert_eq!(host::BuilderGetZCullStorageSize(b), expected);
        assert!(bytes.0[..skip].iter().all(|b| *b == 0x6c));
        assert!(bytes.0[skip + size..].iter().all(|b| *b == 0x6c));

        let mut views = Object([0xca; 8 + 16 + 8]);
        let v = views.0.as_mut_ptr().add(skip).cast();
        host::ViewSetDefaults(v);
        host::ViewSetLevels(v, w, h);
        host::ViewSetLayers(v, z, w);
        host::ViewSetFormat(v, format);
        host::ViewSetSwizzle(v, 2, 3, 4, 5);
        assert_ne!(host::ViewCompare(v, v), 0);
        assert!(views.0[..skip].iter().all(|b| *b == 0xca));
        assert!(views.0[skip + 16..].iter().all(|b| *b == 0xca));

        let mut textures = Object([0xca; 8 + size_of::<TextureFields>()]);
        let mut object: Texture = Object([0; 192]);
        object.fields().d = original.fields().d;
        let size = size_of::<TextureFields>();
        textures.0[skip..skip + size].copy_from_slice(&object.0[..size]);
        let t = textures.0.as_ptr().add(skip).cast();
        assert_eq!(host::GetZCullStorageSize(t), expected);
        assert_ne!(host::Compare(t, t), 0);
        assert!(textures.0[..skip].iter().all(|b| *b == 0xca));
        assert!(textures.0[skip + size..].iter().all(|b| *b == 0xca));
    }
}

// Keep clang as the final linker for the combined sanitizer build.
#[unsafe(export_name = "main")]
pub extern "C" fn compare() -> i32 {
    let mut rng = Random(0x871a_36c4);
    for i in 0..1024 {
        OUNCE.set(((i / 11) & 1) as i32);
        let v = view(i, &mut rng);
        builder(i, &v, &mut rng);
        compact_objects(i);
        LOGS.with_borrow(|[a, b]| assert_eq!(a.len(), b.len(), "round {i}"));
    }
    LOGS.with_borrow(|[a, b]| {
        assert!(a.len() > 18);
        assert_eq!(a, b);
    });
    println!("NVN texture builders, views and textures matched 1024 rounds across 79 entry points");
    0
}
