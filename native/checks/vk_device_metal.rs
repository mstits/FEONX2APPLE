// SPDX-License-Identifier: MIT
//! Apple silicon hardware test for the actual Vulkan-to-Metal device bridge.
//! Uses synthetic bytes, an offscreen kernel, and real Metal resource lifetimes.
mod msl_mount;
mod romfs;
mod vk_bind;
mod vk_desc;
#[allow(unused_imports)]
mod vk_device;
mod vk_format;
mod vk_image;
mod vk_memory;
mod vk_metal;
mod vk_pipeline;
mod vk_shader;
mod vk_swap;
mod vk_table;
mod vk_view;

use std::{
    ffi::{CStr, c_char},
    fs,
    ptr::null_mut,
    sync::atomic::Ordering,
};
use vk_image::Image;
use vk_metal::*;
use vk_pipeline::Pipeline;
use vk_shader::Module;
use vk_table::ShaderInfo;

// Test adapter for the other side of the device interface. No guest threads
// or swapchains exist, and the one real queue is synchronously drained.
mod vk_host {
    use std::sync::atomic::{AtomicU32, Ordering};
    pub(crate) static FAN_PIPES: AtomicU32 = AtomicU32::new(0);
    pub(crate) static WAKES: AtomicU32 = AtomicU32::new(0);
    pub(crate) fn wake_done() {
        WAKES.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn teardown() {
        assert!(!crate::vk_device::device().is_null());
    }
}

#[link(name = "Foundation", kind = "framework")]
#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn feo_vk_shader_offline(key: *const u8) -> *const ShaderInfo;
    fn feo_vk_shader_track(module: *mut Module, ready: i32);
    fn feo_vk_shader_drop(module: *mut Module);
    fn feo_vk_descriptor_texture(view: Id) -> Id;
    fn feo_vk_next_set_gen() -> u64;
    fn feo_vk_instance(log: i32) -> Id;
    fn feo_vk_physical_device() -> Id;
    fn feo_vk_device() -> Id;
    fn feo_vk_queue() -> Id;
    fn h_vkAllocateMemory(dev: Id, info: &Allocation, alloc: Id, out: *mut Id) -> i32;
    fn h_vkMapMemory(dev: Id, memory: Id, offset: u64, size: u64, flags: u32, out: *mut Id) -> i32;
    fn h_vkFreeMemory(dev: Id, memory: Id, alloc: Id);
    fn h_vkCreateBuffer(dev: Id, ci: &BufferInfo, alloc: Id, out: *mut Id) -> i32;
    fn h_vkBindBufferMemory(dev: Id, buffer: Id, memory: Id, offset: u64) -> i32;
    fn h_vkCreateBufferView(dev: Id, ci: &TexelInfo, alloc: Id, out: *mut Id) -> i32;
    fn h_vkDestroyBufferView(dev: Id, v: Id, alloc: Id);
    fn h_vkDestroyBuffer(dev: Id, b: Id, alloc: Id);
    fn h_vkCreateImage(dev: Id, ci: &ImageInfo, alloc: Id, out: *mut *mut Image) -> i32;
    fn h_vkBindImageMemory(dev: Id, image: *mut Image, memory: Id, offset: u64) -> i32;
    fn h_vkCreateImageView(dev: Id, ci: &ViewInfo, alloc: Id, out: *mut Id) -> i32;
    fn h_vkDestroyImageView(dev: Id, v: Id, alloc: Id);
    fn h_vkDestroyImage(dev: Id, image: *mut Image, alloc: Id);
    fn h_vkCreateSampler(dev: Id, ci: &SamplerInfo, alloc: Id, out: *mut Id) -> i32;
    fn h_vkDestroySampler(dev: Id, s: Id, alloc: Id);
    fn h_vkCreateDescriptorPool(dev: Id, info: Id, alloc: Id, out: *mut Id) -> i32;
    fn h_vkDestroyDescriptorPool(dev: Id, pool: Id, alloc: Id);
    fn h_vkCreateDescriptorSetLayout(dev: Id, info: &SetLayoutInfo, alloc: Id, out: *mut Id)
    -> i32;
    fn h_vkDestroyDescriptorSetLayout(dev: Id, layout: Id, alloc: Id);
    fn h_vkAllocateDescriptorSets(dev: Id, info: &Sets, out: *mut Id) -> i32;
    fn objc_initWeak(slot: *mut Id, value: Id) -> Id;
    fn objc_loadWeakRetained(slot: *mut Id) -> Id;
    fn objc_destroyWeak(slot: *mut Id);
    fn puts(value: *const c_char) -> i32;
    fn fflush(file: Id) -> i32;
    fn h_vkCreateComputePipelines(
        dev: Id,
        cache: Id,
        count: u32,
        ci: &Compute,
        alloc: Id,
        out: *mut *mut Pipeline,
    ) -> i32;
    fn h_vkDestroyPipeline(dev: Id, p: *mut Pipeline, alloc: Id);
    fn pthread_mutex_init(p: Id, attr: *const std::ffi::c_void) -> i32;
    fn pthread_cond_init(p: Id, attr: *const std::ffi::c_void) -> i32;
}
unsafe extern "C-unwind" {
    fn feo_vk_shader_init() -> Id;
    fn feo_vk_shader_function(module: *mut Module, library: Id);
    fn feo_vk_shader_compile(source: *const u8, error: *mut u8) -> Id;
    fn dm_vk_teardown();
    fn dm_vk_wake_teardown();
}
// Preserve Darwin's variadic logging ABI without linking the guest stack.
core::arch::global_asm!(".globl _dm_log", "_dm_log:", "b _printf");

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_device_classic() -> Id {
    unsafe { autorelease(MTLCreateSystemDefaultDevice()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_record_alloc(size: usize) -> Id {
    unsafe { calloc(1, size).cast() }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_ext_tex_release(_: u64) {
    panic!("unexpected swapchain")
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_vk_drain() {
    unsafe {
        finish(msg!(vk_device::queue(), "commandBuffer" => Id));
    }
}
unsafe fn finish(cb: Id) {
    unsafe {
        msg!(cb, "commit" => ());
        msg!(cb, "waitUntilCompleted" => ());
        assert_eq!(msg!(cb, "status" => usize), 4);
    }
}

const NIL: Id = std::ptr::null_mut();

#[repr(C)]
struct Allocation {
    header: [u64; 2],
    size: u64,
    kind: u32,
}
#[repr(C)]
struct BufferInfo {
    header: [u64; 2],
    flags: u32,
    size: u64,
    usage: u32,
    sharing: u32,
    count: u32,
    families: Id,
}
#[repr(C)]
struct TexelInfo {
    header: [u64; 2],
    flags: u32,
    buffer: Id,
    format: u32,
    offset: u64,
    range: u64,
}
#[repr(C)]
struct ImageInfo {
    header: [u64; 2],
    flags: u32,
    kind: u32,
    format: u32,
    w: u32,
    h: u32,
    d: u32,
    mips: u32,
    layers: u32,
    samples: u32,
    tiling: u32,
    usage: u32,
}
#[repr(C)]
struct ViewInfo {
    header: [u64; 2],
    flags: u32,
    image: *mut Image,
    kind: u32,
    format: u32,
    components: [u32; 4],
    aspect: u32,
    level: u32,
    levels: u32,
    layer: u32,
    layers: u32,
}
#[repr(C)]
struct SamplerInfo {
    header: [u64; 2],
    flags: u32,
    mag: u32,
    min: u32,
    mip: u32,
    address: [u32; 3],
    bias: f32,
    aniso: u32,
    max_aniso: f32,
    compare: u32,
    op: u32,
    low: f32,
    high: f32,
    border: u32,
    unnormalized: u32,
}
#[repr(C)]
struct Compute {
    header: [u64; 3],
    stage: [u64; 2],
    flags: u32,
    kind: u32,
    module: *mut Module,
    name: *const c_char,
    spec: Id,
    layout: Id,
    base: Id,
    index: i32,
}
#[repr(C)]
struct Region([usize; 3], [usize; 3]);
#[repr(C)]
struct Binding {
    binding: u32,
    kind: u32,
    count: u32,
    stages: u32,
    immutable: *const Id,
}
#[repr(C)]
struct SetLayoutInfo {
    header: [u64; 2],
    flags: u32,
    count: u32,
    bindings: *const Binding,
}
#[repr(C)]
struct Sets {
    header: [u64; 2],
    pool: Id,
    count: u32,
    layouts: *const Id,
}

/// Destroy the original handles before replay. The descriptor set owns the
/// sampler and layout until its pool is reset or the device is torn down.
unsafe fn keep_sampler(n: u32, pool: Id, sampler: Id, slot: *mut Id) {
    unsafe {
        let owner = *sampler.cast::<Id>().add(1);
        assert_eq!(objc_initWeak(slot, owner), owner);
        let binding = Binding {
            binding: n % 64,
            kind: 0,
            count: 1,
            stages: 16,
            immutable: &sampler,
        };
        let layout = SetLayoutInfo {
            header: [0; 2],
            flags: 0,
            count: 1,
            bindings: &binding,
        };
        let mut handle = NIL;
        assert_eq!(
            h_vkCreateDescriptorSetLayout(NIL, &layout, NIL, &mut handle),
            0
        );
        let alloc = Sets {
            header: [0; 2],
            pool,
            count: 1,
            layouts: &handle,
        };
        let mut set = NIL;
        assert_eq!(h_vkAllocateDescriptorSets(NIL, &alloc, &mut set), 0);
        assert!(!set.is_null());
        h_vkDestroyDescriptorSetLayout(NIL, handle, NIL);
        h_vkDestroySampler(NIL, sampler, NIL);
    }
}

unsafe fn memory(bytes: u64) -> (Id, *mut u8) {
    unsafe {
        let mut mem = NIL;
        let mut base = NIL;
        let allocation = Allocation {
            header: [0; 2],
            size: bytes,
            kind: 1,
        };
        assert_eq!(h_vkAllocateMemory(NIL, &allocation, NIL, &mut mem), 0);
        assert_eq!(h_vkMapMemory(NIL, mem, 0, bytes, 0, &mut base), 0);
        assert!(!base.is_null());
        (mem, base.cast())
    }
}

unsafe fn resources(n: u32, pool: Id, slot: *mut Id) {
    unsafe {
        let (w, h) = (1 + n % 37, 1 + (n / 7) % 11);
        let mut ci = ImageInfo {
            header: [0; 2],
            flags: 0,
            kind: 1,
            format: 1,
            w,
            h,
            d: 1,
            mips: 1,
            layers: 1,
            samples: 1,
            tiling: 1,
            usage: 4,
        };
        let mut image = null_mut();
        assert_eq!(h_vkCreateImage(NIL, &ci, NIL, &mut image), 0);
        let pitch = (*image).pitch as usize;
        let length = (*image).size;
        let (mem, base) = memory(length + 256);
        assert_eq!(h_vkBindImageMemory(NIL, image, mem, 256), 0);
        assert_eq!(h_vkBindImageMemory(NIL, image, mem, 256), -2);
        let src = std::slice::from_raw_parts_mut(base.add(256), length as usize);
        for (i, v) in src.iter_mut().enumerate() {
            *v = (n as usize + i * 13) as u8;
        }
        // The converted image keeps its own reference across memory free.
        h_vkFreeMemory(NIL, mem, NIL);
        vk_device::conv_sync();
        assert_eq!((*image).synced, 1);
        let mut actual = vec![0; 2 * (w * h) as usize];
        let region = Region([0; 3], [w as usize, h as usize, 1]);
        msg!((*image).texture, "getBytes:bytesPerRow:fromRegion:mipmapLevel:" => (),
            actual.as_mut_ptr() => *mut u8, 2 * w as usize => usize, region => Region, 0 => usize);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let v = src[y * pitch + x];
                let at = 2 * (y * w as usize + x);
                assert_eq!(actual[at..at + 2], [(v >> 4) * 17, (v & 15) * 17]);
            }
        }
        vk_device::conv_sync();
        h_vkDestroyImage(NIL, image, NIL);
        h_vkDestroyImage(NIL, image, NIL);

        ci.format = 37;
        assert_eq!(h_vkCreateImage(NIL, &ci, NIL, &mut image), 0);
        let (mem, _) = memory((*image).size + 256);
        assert_eq!(h_vkBindImageMemory(NIL, image, mem, 256), 0);
        let direct = (*image).texture;
        assert!(!msg!(direct, "buffer" => Id).is_null());
        assert_eq!(msg!(direct, "bufferOffset" => usize), 256);
        let alias = ViewInfo {
            header: [0; 2],
            flags: 0,
            image,
            kind: 1,
            format: 37,
            components: [0; 4],
            aspect: 1,
            level: 0,
            levels: 1,
            layer: 0,
            layers: 1,
        };
        let mut handle = NIL;
        assert_eq!(h_vkCreateImageView(NIL, &alias, NIL, &mut handle), 0);
        h_vkFreeMemory(NIL, mem, NIL);
        h_vkDestroyImage(NIL, image, NIL);
        assert_eq!(*handle.cast::<Id>(), direct);
        assert_eq!(msg!(direct, "width" => usize), w as usize);
        h_vkDestroyImageView(NIL, handle, NIL);

        ci.w = 32 + n % 12;
        ci.h = 16 + n % 8;
        ci.tiling = 0;
        ci.mips = 3;
        ci.layers = 2;
        assert_eq!(h_vkCreateImage(NIL, &ci, NIL, &mut image), 0);
        let level = n % 3;
        let view = ViewInfo {
            header: [0; 2],
            flags: 0,
            image,
            kind: 1,
            format: 37,
            components: [5, 4, 3, 6],
            aspect: 1,
            level,
            levels: 1,
            layer: n % 2,
            layers: 1,
        };
        let mut handle = NIL;
        assert_eq!(h_vkCreateImageView(NIL, &view, NIL, &mut handle), 0);
        h_vkDestroyImage(NIL, image, NIL);
        let texture = *handle.cast::<Id>();
        assert_eq!(msg!(texture, "width" => usize), (ci.w >> level) as usize);
        assert_eq!(msg!(texture, "height" => usize), (ci.h >> level) as usize);
        assert_eq!(msg!(texture, "pixelFormat" => usize), 70);
        h_vkDestroyImageView(NIL, handle, NIL);

        let s = SamplerInfo {
            header: [0; 2],
            flags: 0,
            mag: n & 1,
            min: (n >> 1) & 1,
            mip: (n >> 2) & 1,
            address: [n % 5, (n / 4) % 5, (n / 9) % 5],
            bias: (n % 13) as f32 - 6.,
            aniso: 1,
            max_aniso: (1 + n % 16) as f32,
            compare: n & 1,
            op: n % 8,
            low: 0.,
            high: 8.,
            border: n % 6,
            unnormalized: 0,
        };
        assert_eq!(h_vkCreateSampler(NIL, &s, NIL, &mut handle), 0);
        let pair = handle.cast::<Id>();
        let owner = *pair.add(1);
        assert!(!(*pair).is_null());
        assert_eq!(msg!(owner, "state" => Id), *pair);
        keep_sampler(n, pool, handle, slot);
        assert_eq!(objc_loadWeakRetained(slot), owner);
        let descriptor = msg!(owner, "descriptor" => Id);
        assert_eq!(msg!(descriptor, "lodBias" => f32), s.bias);
        assert_eq!(
            msg!(descriptor, "maxAnisotropy" => usize),
            s.max_aniso as usize
        );
        assert!(msg!(owner, "argumentState" => Id).is_null());
        let argument = msg!(owner, "argumentSampler" => Id);
        assert!(!argument.is_null());
        assert_eq!(msg!(owner, "argumentState" => Id), argument);
        assert_eq!(msg!(owner, "argumentSampler" => Id), argument);
        release(owner);

        let (mem, _) = memory(4096);
        let mut buffer = NIL;
        let ci = BufferInfo {
            header: [0; 2],
            flags: 0,
            size: 4096,
            usage: 4,
            sharing: 0,
            count: 0,
            families: NIL,
        };
        assert_eq!(h_vkCreateBuffer(NIL, &ci, NIL, &mut buffer), 0);
        assert_eq!(h_vkBindBufferMemory(NIL, buffer, mem, 0), 0);
        let range = 256 * (1 + u64::from(n % 8));
        let view = TexelInfo {
            header: [0; 2],
            flags: 0,
            buffer,
            format: 37,
            offset: 256,
            range,
        };
        assert_eq!(h_vkCreateBufferView(NIL, &view, NIL, &mut handle), 0);
        let texture = feo_vk_descriptor_texture(handle);
        assert_eq!(msg!(texture, "width" => usize), range as usize / 4);
        assert_eq!(feo_vk_descriptor_texture(handle), texture);
        h_vkDestroyBufferView(NIL, handle, NIL);
        h_vkDestroyBuffer(NIL, buffer, NIL);
        h_vkFreeMemory(NIL, mem, NIL);
        assert_eq!(vk_device::MEM_BYTES.load(Ordering::Relaxed), 0);
    }
}

unsafe fn kernel(lib: Id) {
    unsafe {
        let key = c"a123456789abcdef";
        let info = feo_vk_shader_offline(key.as_ptr().cast());
        assert!(!info.is_null());
        let module = calloc(1, size_of::<Module>()).cast::<Module>();
        (*module).key = *b"a123456789abcdef\0";
        (*module).info = info;
        feo_vk_shader_function(module, lib);
        assert!(!(*module).function.is_null());
        feo_vk_shader_track(module, 1);
        let ci = Compute {
            header: [0; 3],
            stage: [0; 2],
            flags: 0,
            kind: 32,
            module,
            name: c"main".as_ptr(),
            spec: NIL,
            layout: NIL,
            base: NIL,
            index: -1,
        };
        let mut pipeline = null_mut();
        assert_eq!(
            h_vkCreateComputePipelines(NIL, NIL, 1, &ci, NIL, &mut pipeline),
            0
        );
        assert_eq!((*pipeline).workgroup, [4, 1, 1]);
        assert!(!(*pipeline).cpso.is_null());
        feo_vk_shader_drop(module);
        let buf = msg!(vk_device::device(), "newBufferWithLength:options:" => Id, 1024 => usize, 0 => usize);
        let contents = msg!(buf, "contents" => *mut u32);
        for i in 0..256 {
            contents.add(i).write(i as u32 + 71);
        }
        let cb = msg!(vk_device::queue(), "commandBuffer" => Id);
        let enc = msg!(cb, "computeCommandEncoder" => Id);
        msg!(enc, "setComputePipelineState:" => (), (*pipeline).cpso => Id);
        msg!(enc, "setBuffer:offset:atIndex:" => (), buf => Id, 0 => usize, 0 => usize);
        #[repr(C)]
        struct Size(usize, usize, usize);
        msg!(
            enc,
            "dispatchThreadgroups:threadsPerThreadgroup:" => (),
            Size(64,
            1,
            1) => Size,
            Size(4,
            1,
            1) => Size,
        );
        msg!(enc, "endEncoding" => ());
        finish(cb);
        for i in 0..256 {
            assert_eq!(*contents.add(i), 4 * i as u32 + 213);
        }
        release(buf);
        h_vkDestroyPipeline(NIL, pipeline, NIL);
    }
}

fn trailer() {
    use std::io::Write;
    let base = std::path::PathBuf::from(std::env::var_os("DM_MSL_DIR").unwrap());
    let mut data = vec![0; 16384];
    data[..8].copy_from_slice(b"DMROMFS1");
    data[8] = 32;
    let mut inner = vec![0; 32];
    let mut entries = Vec::new();
    let mut names = Vec::new();
    for (name, a, b) in [
        ("", 1, 1),
        ("vk", 2, 2),
        ("vk_shaders.metallib", 0, 0),
        ("vk_shaders.tsv", 0, 0),
    ] {
        let (offset, len) = if a == 0 {
            let bytes = fs::read(base.join("vk").join(name)).unwrap();
            let offset = inner.len();
            inner.extend_from_slice(&bytes);
            (offset, bytes.len())
        } else {
            (a, b)
        };
        entries.extend(offset.to_le_bytes());
        entries.extend(len.to_le_bytes());
        entries.extend((names.len() as u32).to_le_bytes());
        entries.extend((name.len() as u16).to_le_bytes());
        entries.extend([u8::from(a == 0), 0]);
        names.extend_from_slice(name.as_bytes());
    }
    entries.extend(names);
    inner[..8].copy_from_slice(b"DMROMFS1");
    let index = inner.len().to_le_bytes();
    inner[8..16].copy_from_slice(&index);
    inner[16..24].copy_from_slice(&entries.len().to_le_bytes());
    inner[24] = 4;
    inner.extend(entries);
    let mut footer = [0u8; 64];
    footer[..8].copy_from_slice(b"DMMSLTR1");
    footer[8] = 1;
    footer[12] = 1;
    footer[16] = 32;
    footer[24..32].copy_from_slice(&data.len().to_le_bytes());
    footer[32..40].copy_from_slice(&inner.len().to_le_bytes());
    data.extend(inner);
    data.resize(data.len().next_multiple_of(8), 0);
    let mut f = fs::File::create_new(base.join("image")).unwrap();
    f.write_all(&data).unwrap();
    f.write_all(&footer).unwrap();
}

fn main() {
    let archive = std::env::var_os("DM_ROMFS").is_some();
    if !archive {
        trailer();
    }
    pool(|| unsafe {
        let values = [
            feo_vk_instance(0),
            feo_vk_physical_device(),
            feo_vk_device(),
            feo_vk_queue(),
        ];
        for (i, &v) in values.iter().enumerate() {
            assert!(!v.is_null() && !values[..i].contains(&v));
        }
        assert!(!vk_device::event().is_null());
        if vk_device::ts_ok() {
            assert!(!vk_device::ts_set().is_null());
        }
        let lib = feo_vk_shader_init();
        assert!(!lib.is_null());
        kernel(lib);
        let source=c"#include <metal_stdlib>\nusing namespace metal; kernel void vk_a123456789abcdef(device uint *data [[buffer(0)]], uint id [[thread_position_in_grid]]) { data[id] = data[id] * 3 + id; }";
        let mut error = [0; 256];
        let rt = feo_vk_shader_compile(source.as_ptr().cast(), error.as_mut_ptr());
        assert!(!rt.is_null(), "{:?}", CStr::from_ptr(error.as_ptr().cast()));
        kernel(rt);
        release(rt);
        let mut descriptor_pool = NIL;
        assert_eq!(
            h_vkCreateDescriptorPool(NIL, NIL, NIL, &mut descriptor_pool),
            0
        );
        let mut weak = [NIL; 256];
        let slots = weak.as_mut_ptr();
        for n in 0..256 {
            pool(|| resources(n, descriptor_pool, slots.add(n as usize)));
            assert_eq!(feo_vk_next_set_gen(), 2 * u64::from(n) + 2);
            let mut key = [0u8; 16];
            key[0] = 1;
            key[1] = n as u8 & 1;
            key[2] = n as u8 % 8;
            key[3] = 1;
            key[8] = n as u8;
            let state = vk_device::dss_get(key.as_mut_ptr().cast());
            assert!(!state.is_null());
            assert_eq!(vk_device::dss_get(key.as_mut_ptr().cast()), state);
        }
        let swap = calloc(1, size_of::<vk_swap::Swapchain>()).cast::<vk_swap::Swapchain>();
        assert_eq!(pthread_mutex_init((&raw mut (*swap).mutex).cast(), NIL), 0);
        assert_eq!(pthread_cond_init((&raw mut (*swap).cond).cast(), NIL), 0);
        vk_device::track_swap(swap.cast());
        dm_vk_wake_teardown();
        assert_eq!(vk_device::untrack(swap.cast()), 1);
        vk_device::drop_swap(swap.cast());
        assert_eq!(vk_host::WAKES.load(Ordering::SeqCst), 1);
        dm_vk_teardown();
        for i in 0..256 {
            let slot = slots.add(i);
            assert!(objc_loadWeakRetained(slot).is_null());
            objc_destroyWeak(slot);
        }
        // Teardown has already released the sets. A stale pool head must
        // never be dereferenced while freeing the remaining pool handle.
        h_vkDestroyDescriptorPool(NIL, descriptor_pool, NIL);
        puts(c"".as_ptr());
        fflush(NIL);
        assert!(vk_device::device().is_null());
        assert_eq!(feo_vk_next_set_gen(), 1);
    });
    println!(
        "Vulkan Metal resources, sampler ownership, shaders, and teardown passed 256 rounds ({})",
        if archive {
            "mapped trailer"
        } else {
            "directory"
        }
    );
}
