// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal allocations backing Vulkan memory, images, and image/texel views.
//! A new* message contributes a +1 reference to the destination field.
//! Aliases, including converted images' backing buffers, retain separately.
use super::{
    lifetime::{Kind, track},
    *,
};
use crate::{
    vk_image::{CreateInfo, Format, Image, Plan, feo_vk_image_slots, feo_vk_image_stage},
    vk_memory::{Memory, View as BufferView, feo_vk_mem_buf},
    vk_view::{View, ViewPlan},
};
unsafe extern "C" {
    fn pthread_mutex_init(mutex: Id, attr: Data) -> i32;
    fn feo_vk_conv_unpack(
        kind: i32,
        src: *const u8,
        dst: *mut u8,
        width: u32,
        height: u32,
        pitch: u32,
    );
    fn realloc(p: Id, n: usize) -> Id;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_memory_track(m: *mut Memory) {
    track(m.cast(), Kind::Memory);
    unsafe {
        olog!(
            "AllocateMemory %p %llu bytes type %u",
            m,
            (*m).size,
            (*m).kind
        );
    }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_bview_track(view: Id) {
    track(view, Kind::BufferView);
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_memory_untrack(handle: Id) -> i32 {
    untrack(handle)
}
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn feo_vk_memory_drop(m: *mut Memory) {
    unsafe {
        release((*m).buffer);
        free(m.cast());
    }
}
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn feo_vk_bview_drop(v: *mut BufferView) {
    unsafe {
        release((*v).texture);
        free(v.cast());
    }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_memory_mutex() -> Id {
    static ONCE: Once = Once::new();
    // Darwin arm64 pthread_mutex_t has eight words including its signature.
    static mut MUTEX: [u64; 8] = [0; 8];
    let p = (&raw mut MUTEX).cast();
    ONCE.call_once(|| unsafe {
        assert_eq!(pthread_mutex_init(p, null()), 0);
    });
    p
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_memory_account(delta: u64) {
    MEM_BYTES.fetch_add(delta, SeqCst);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_new_shared_buffer(m: *mut Memory, len: usize) -> Id {
    unsafe {
        let buf = msg!(device(), "newBufferWithLength:options:" => Id, len => usize, 0 => usize);
        (*m).buffer = buf;
        buf
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_memory_contents(memory: Id, out: *mut Id) -> i32 {
    pool(|| unsafe {
        let b = feo_vk_mem_buf(memory);
        if b.is_null() {
            return 0;
        }
        out.write(msg!(b, "contents" => Id));
        1
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_new_texel_buffer(
    v: *mut BufferView,
    b: Id,
    w: usize,
    off: usize,
    bytes: usize,
) -> Id {
    pool(|| unsafe {
        let pixel = (*(*v).format).pixel;
        let td = msg!(
            class(c"MTLTextureDescriptor"),
            "textureBufferDescriptorWithPixelFormat:width:resourceOptions:usage:" => Id,
            pixel => usize,
            w => usize,
            0 => usize,
            1 => usize,
        );
        let tex = msg!(
            b,
            "newTextureWithDescriptor:offset:bytesPerRow:" => Id,
            td => Id,
            off => usize,
            bytes => usize,
        );
        (*v).texture = tex;
        tex
    })
}

#[derive(Default)]
struct Converted {
    images: *mut *mut Image,
    count: usize,
    capacity: usize,
    scratch: *mut u8,
    scratch_capacity: usize,
}
// All access, including removal before freeing a converted image, is serialized.
unsafe impl Send for Converted {}
static CONVERTED: std::sync::LazyLock<Mutex<Converted>> = std::sync::LazyLock::new(Mutex::default);
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_resize(p: Id, n: usize) -> Id {
    unsafe {
        let p = realloc(p, n);
        if p.is_null() {
            oom(n);
        }
        p
    }
}
unsafe fn update(image: *mut Image, add: bool) {
    let mut guard = CONVERTED.lock().unwrap();
    let c = &mut *guard;
    unsafe {
        feo_vk_image_slots(
            image,
            i32::from(add),
            &mut c.images,
            &mut c.count,
            &mut c.capacity,
        );
    }
}
#[repr(C)]
struct Region {
    origin: [usize; 3],
    size: [usize; 3],
}

pub(crate) unsafe fn conv_sync() {
    let mut guard = CONVERTED.lock().unwrap();
    let c = &mut *guard;
    unsafe {
        for i in 0..c.count {
            let im = &mut **c.images.add(i);
            if im.buffer.is_null() || im.texture.is_null() {
                continue;
            }
            let row = feo_vk_image_stage(
                im,
                msg!(im.buffer, "contents" => *const u8),
                msg!(im.buffer, "length" => usize),
                &mut c.scratch,
                &mut c.scratch_capacity,
            );
            if row == 0 {
                continue;
            }
            feo_vk_conv_unpack(
                (*im.format).conversion.into(),
                im.shadow,
                c.scratch,
                im.width,
                im.height,
                im.pitch,
            );
            let region = Region {
                origin: [0; 3],
                size: [im.width as usize, im.height as usize, 1],
            };
            msg!(
                im.texture,
                "replaceRegion:mipmapLevel:withBytes:bytesPerRow:" => (),
                region => Region,
                0 => usize,
                c.scratch => *const u8,
                row => usize,
            );
            im.synced = 1;
        }
    }
}
pub(super) unsafe fn teardown() {
    let old = std::mem::take(&mut *CONVERTED.lock().unwrap());
    unsafe {
        free(old.images.cast());
        free(old.scratch.cast());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_init() {
    unsafe { init() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_alignment(pixel: usize) -> usize {
    unsafe {
        msg!(device(), "minimumLinearTextureAlignmentForPixelFormat:" => usize, pixel => usize)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_unmapped(format: u32) {
    unsafe {
        log!("[RED] image format %d not mapped", format);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_create(
    ci: &CreateInfo,
    f: &Format,
    plan: *mut Plan,
) -> *mut Image {
    unsafe {
        let Some(p) = plan.as_mut() else {
            return allocate(size_of::<Image>()).cast();
        };
        if ci.tiling == 1 {
            warn_once!(
                "linear image %ux%u format %d levels %u layers %u: content does not follow the bound memory",
                ci.width,
                ci.height,
                ci.vk,
                ci.mips,
                ci.layers
            );
        }
        pool(|| {
            let td = temporary(c"MTLTextureDescriptor");
            msg!(td, "setPixelFormat:" => (), f.pixel => usize);
            msg!(td, "setWidth:" => (), p.width as usize => usize);
            msg!(td, "setHeight:" => (), p.height as usize => usize);
            msg!(td, "setDepth:" => (), p.depth as usize => usize);
            msg!(td, "setMipmapLevelCount:" => (), p.mips as usize => usize);
            msg!(td, "setSampleCount:" => (), p.samples as usize => usize);
            msg!(td, "setTextureType:" => (), p.texture_type => usize);
            msg!(td, "setArrayLength:" => (), p.array_length => usize);
            msg!(td, "setUsage:" => (), p.usage => usize);
            msg!(td, "setStorageMode:" => (), 2 => usize);
            let texture = msg!(device(), "newTextureWithDescriptor:" => Id, td => Id);
            if texture.is_null() {
                log!(
                    "[RED] cannot create image %ux%ux%u format %d levels %u layers %u",
                    ci.width,
                    ci.height,
                    ci.depth,
                    ci.vk,
                    ci.mips,
                    p.layers
                );
                return null_mut();
            }
            p.width = msg!(td, "width" => usize) as u32;
            p.height = msg!(td, "height" => usize) as u32;
            p.depth = msg!(td, "depth" => usize) as u32;
            p.mips = msg!(td, "mipmapLevelCount" => usize) as u32;
            let image = allocate(size_of::<Image>()).cast::<Image>();
            (*image).texture = texture;
            image
        })
    }
}
pub(super) unsafe fn drop_image(im: *mut Image) {
    unsafe {
        release((*im).buffer);
        release((*im).texture);
        free((*im).shadow.cast());
        free(im.cast());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_publish(ptr: *mut Image, linear: i32) {
    track(ptr.cast(), Kind::Image);
    unsafe {
        let i = &*ptr;
        if linear != 0 {
            olog!(
                "CreateImage %p %ux%u format %d linear (pitch %u) usage %#x",
                ptr,
                i.width,
                i.height,
                i.vk,
                i.pitch,
                i.usage
            );
        } else {
            olog!(
                "CreateImage %p %ux%ux%u format %d levels %u layers %u usage %#x",
                ptr,
                i.width,
                i.height,
                i.depth,
                i.vk,
                i.mips,
                i.layers,
                i.usage
            );
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_image_detach(image: Id) -> i32 {
    untrack(image)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_dispose(im: *mut Image) {
    unsafe {
        if !(*im).shadow.is_null() {
            update(im, false);
        }
        drop_image(im);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_bind(
    im: &mut Image,
    memory: Id,
    offset: u64,
    usage: usize,
    converted: i32,
) -> i32 {
    unsafe {
        let offset = offset as usize;
        let buffer = feo_vk_mem_buf(memory);
        if buffer.is_null() {
            return 0;
        }
        pool(|| {
            if converted != 0 {
                let len = msg!(buffer, "length" => usize);
                if offset > len
                    || im.size as usize > len - offset
                    || msg!(buffer, "contents" => Id).is_null()
                {
                    return 0;
                }
            }
            let td = msg!(class(c"MTLTextureDescriptor"), "texture2DDescriptorWithPixelFormat:width:height:mipmapped:" => Id,
                (*im.format).pixel => usize, im.width as usize => usize, im.height as usize => usize, false => bool);
            msg!(td, "setStorageMode:" => (), 0 => usize);
            if converted == 0 {
                msg!(td, "setResourceOptions:" => (), 0 => usize);
            }
            msg!(td, "setUsage:" => (), usage => usize);
            let tex = if converted != 0 {
                msg!(device(), "newTextureWithDescriptor:" => Id, td => Id)
            } else {
                msg!(
                    buffer,
                    "newTextureWithDescriptor:offset:bytesPerRow:" => Id,
                    td => Id,
                    offset => usize,
                    im.pitch as usize => usize,
                )
            };
            release(std::mem::replace(&mut im.texture, tex));
            if tex.is_null() {
                if converted == 0 {
                    log!(
                        "[RED] cannot create linear image %ux%u format %d (offset %llu pitch %u)",
                        im.width,
                        im.height,
                        im.vk,
                        offset,
                        im.pitch
                    );
                }
                return 0;
            }
            if converted != 0 {
                strong(&raw mut im.buffer, buffer);
            }
            1
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_track(image: *mut Image) {
    unsafe {
        (*image).shadow = allocate((*image).size as usize).cast();
        update(image, true);
    }
}

#[repr(C)]
struct Range(usize, usize);
#[repr(C)]
struct Swizzle([u8; 4]);

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_view_attach(view: *mut View, p: &ViewPlan) {
    unsafe {
        let image = &*(*view).image;
        let tex = image.texture;
        (*view).texture = if p.whole != 0
            && p.pixel == msg!(tex, "pixelFormat" => usize)
            && p.kind == msg!(tex, "textureType" => usize)
        {
            retain(tex)
        } else {
            pool(|| {
                let levels = Range(p.base_level as usize, p.levels as usize);
                let slices = if p.kind == 7 {
                    Range(0, 1)
                } else {
                    Range(p.base_layer as usize, p.layers as usize)
                };
                let result = msg!(
                    tex,
                    "newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:" => Id,
                    p.pixel => usize,
                    p.kind => usize,
                    levels => Range,
                    slices => Range,
                    Swizzle(p.swizzle) => Swizzle,
                );
                if result.is_null() {
                    log!(
                        "[RED] cannot create image view: format %d → %lu type %lu levels %u+%u layers %u+%u",
                        image.vk,
                        p.pixel,
                        p.kind,
                        p.base_level,
                        p.levels,
                        p.base_layer,
                        p.layers
                    );
                }
                result
            })
        };
        track(view.cast(), Kind::View);
    }
}
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn feo_vk_view_drop(view: *mut View) {
    unsafe {
        release((*view).texture);
        free(view.cast());
    }
}
