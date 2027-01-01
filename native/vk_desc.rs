// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan descriptor layouts, pools, updates and pipeline compatibility.
//!
//! The renderer shares these C handles with command recording and replay.
//! Callers supply Vulkan-valid input arrays and externally synchronize pool
//! and set changes. Descriptors own strong references to resolved objects
//! so replay can use them after the original guest handles are destroyed.
use std::{
    ffi::{c_char, c_void},
    ptr::{self, null_mut},
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
};

type Ptr = *mut c_void;
type Data = *const c_void;
const MAX_BINDINGS: usize = 64;
const PUSH_LAYOUT: u32 = 1;
const PUSH_TEMPLATE: u32 = 1;
const OUT_OF_HOST_MEMORY: i32 = -1;
const FEATURE_NOT_PRESENT: i32 = -8;

const SAMPLER: u32 = 0;
const COMBINED_IMAGE_SAMPLER: u32 = 1;
const SAMPLED_IMAGE: u32 = 2;
const STORAGE_IMAGE: u32 = 3;
const UNIFORM_TEXEL: u32 = 4;
const STORAGE_TEXEL: u32 = 5;
const UNIFORM_BUFFER: u32 = 6;
const STORAGE_BUFFER: u32 = 7;
const DYNAMIC_UNIFORM: u32 = 8;
const DYNAMIC_STORAGE: u32 = 9;
const INPUT_ATTACHMENT: u32 = 10;

unsafe extern "C" {
    fn dm_log(fmt: *const c_char, ...);
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: Ptr);
    fn objc_storeStrong(slot: *mut Ptr, value: Ptr);
    fn feo_vk_dsl_track(layout: *mut Layout);
    fn feo_vk_dsl_untrack(layout: *mut Layout) -> i32;
    fn feo_vk_set_track(set: *mut Set);
    fn feo_vk_set_untrack(set: *mut Set) -> i32;
    fn feo_vk_next_set_gen() -> u64;
    fn feo_vk_descriptor_buffer(mem: Ptr) -> Ptr;
    fn feo_vk_descriptor_texture(view: Ptr) -> Ptr;
}

unsafe fn allocate<T>(count: usize) -> *mut T {
    let p = unsafe { calloc(count, size_of::<T>()) };
    if p.is_null() {
        let bytes = count.saturating_mul(size_of::<T>());
        unsafe { dm_log(c"[dm] FATAL [vk] out of memory %zu".as_ptr(), bytes) };
        std::process::abort();
    }
    p.cast()
}

// Mirror RED1's per-call-site diagnostics.
macro_rules! red_once {
    ($message:expr, $value:expr) => {{
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            dm_log($message.as_ptr(), $value);
        }
    }};
}

#[repr(C)]
struct Header {
    ty: u32,
    next: Data,
}
#[repr(C)]
struct LayoutInfo {
    header: Header,
    flags: u32,
    count: u32,
    bindings: *const BindingInfo,
}
#[repr(C)]
struct BindingInfo {
    binding: u32,
    ty: u32,
    count: u32,
    stages: u32,
    immutable: *const *const Sampler,
}
#[repr(C)]
struct Binding {
    binding: u32,
    count: u32,
    base: u32,
    ty: u32,
    stages: u32,
    dynamic: i32,
    immutable: i32,
}
#[repr(C)]
struct Layout {
    refs: AtomicI32,
    count: u32,
    total: u32,
    dynamic: u32,
    flags: u32,
    key: u64,
    bindings: [Binding; MAX_BINDINGS],
    index: [i8; 128],
    immutable: *mut Ptr,
}

#[repr(C)]
struct AllocateInfo {
    header: Header,
    pool: *mut Pool,
    count: u32,
    layouts: *const *mut Layout,
}
#[repr(C)]
struct Pool {
    head: *mut Set,
}
#[repr(C)]
struct Set {
    layout: *mut Layout,
    pool: *mut Pool,
    prev: *mut Set,
    next: *mut Set,
    descriptors: *mut Descriptor,
    generation: u64,
}
#[repr(C)]
pub(crate) struct Descriptor {
    pub(crate) buffer: Ptr,
    pub(crate) offset: u64,
    pub(crate) texture: Ptr,
    pub(crate) sampler: Ptr,
}
#[repr(C)]
struct Sampler {
    state: Ptr,
    object: Ptr,
}
#[repr(C)]
struct Buffer {
    size: u64,
    usage: u32,
    memory: Ptr,
    offset: u64,
}
#[repr(C)]
struct ImageInfo {
    sampler: *const Sampler,
    view: *const Ptr, // VkImageView_T starts with the retained texture
    layout: u32,
}
#[repr(C)]
struct BufferInfo {
    buffer: *const Buffer,
    offset: u64,
    range: u64,
}
#[repr(C)]
struct Write {
    header: Header,
    set: *mut Set,
    binding: u32,
    first: u32,
    count: u32,
    ty: u32,
    images: *const ImageInfo,
    buffers: *const BufferInfo,
    views: *const Ptr,
}
#[repr(C)]
struct CopyInfo {
    header: Header,
    src: *mut Set,
    src_binding: u32,
    src_first: u32,
    dst: *mut Set,
    dst_binding: u32,
    dst_first: u32,
    count: u32,
}
#[repr(C)]
struct TemplateInfo {
    header: Header,
    flags: u32,
    count: u32,
    entries: *const TemplateEntry,
    ty: u32,
    layout: *mut Layout,
    bind_point: u32,
    pipeline: *mut Pipeline,
    set: u32,
}
#[repr(C)]
struct TemplateEntry {
    binding: u32,
    first: u32,
    count: u32,
    ty: u32,
    offset: usize,
    stride: usize,
}
#[repr(C)]
struct Template {
    count: u32,
    bind_point: u32,
    entries: [TemplateEntry; 0],
}
#[repr(C)]
struct PipelineInfo {
    header: Header,
    flags: u32,
    count: u32,
    layouts: *const *mut Layout,
    range_count: u32,
    ranges: *const Range,
}
#[repr(C)]
struct Range {
    stages: u32,
    offset: u32,
    size: u32,
}
#[repr(C)]
struct Pipeline {
    count: u32,
    push_size: u32,
    layouts: [*mut Layout; 8],
    compat: [u64; 8],
}
const _: () = {
    assert!(size_of::<Layout>() == 1960);
    assert!(std::mem::offset_of!(Layout, immutable) == 1952);
    assert!(size_of::<LayoutInfo>() == 32 && size_of::<BindingInfo>() == 24);
    assert!(size_of::<Set>() == 48 && size_of::<Descriptor>() == 32);
    assert!(size_of::<AllocateInfo>() == 40 && size_of::<Pool>() == 8);
    assert!(size_of::<Write>() == 64 && size_of::<CopyInfo>() == 56);
    assert!(size_of::<BufferInfo>() == 24 && size_of::<ImageInfo>() == 24);
    assert!(size_of::<Template>() == 8 && size_of::<TemplateEntry>() == 32);
    assert!(std::mem::offset_of!(TemplateInfo, bind_point) == 48);
    assert!(size_of::<PipelineInfo>() == 48 && size_of::<Pipeline>() == 136);
};

fn fold(h: u64, word: impl Into<u64>) -> u64 {
    let mixed = word
        .into()
        .wrapping_add(0x9e3779b97f4a7c15)
        .wrapping_add(h << 6)
        .wrapping_add(h >> 2);
    (h ^ mixed).max(1) // Zero denotes an unbound layout.
}

unsafe fn sampler_object(sampler: *const Sampler) -> Ptr {
    unsafe { sampler.as_ref().map_or(null_mut(), |s| s.object) }
}

// Most descriptor slots use only one of three strong fields. Skip calls
// into the Objective-C runtime for the empty fields on pool reset.
unsafe fn clear_strong(slot: *mut Ptr) {
    unsafe {
        if !(*slot).is_null() {
            objc_storeStrong(slot, null_mut());
        }
    }
}

#[unsafe(export_name = "h_vkCreateDescriptorSetLayout")]
unsafe extern "C" fn create_layout(
    _: Ptr,
    info: *const LayoutInfo,
    _: Data,
    out: *mut *mut Layout,
) -> i32 {
    unsafe {
        let info = &*info;
        if info.count as usize > MAX_BINDINGS {
            dm_log(
                c"[dm] [vk] [RED] descriptor set layout with %u bindings, over %d".as_ptr(),
                info.count,
                MAX_BINDINGS as i32,
            );
            return OUT_OF_HOST_MEMORY;
        }
        let p = allocate::<Layout>(1);
        let layout = &mut *p;
        layout.index.fill(-1);
        layout.refs = AtomicI32::new(1);
        layout.flags = info.flags;

        // Dynamic offsets follow binding order. Sort indices on the guest
        // stack, preserving input order even for repeated binding numbers.
        let mut order = [0u8; MAX_BINDINGS];
        let order = &mut order[..info.count as usize];
        for (i, index) in order.iter_mut().enumerate() {
            *index = i as u8;
        }
        let binding = |i: u8| &*info.bindings.add(i as usize);
        order.sort_unstable_by_key(|&i| (binding(i).binding, i));
        let mut immutable = false;
        for &i in order.iter() {
            let src = binding(i);
            let Some(index) = layout.index.get_mut(src.binding as usize) else {
                dm_log(
                    c"[dm] [vk] [RED] binding number %u over 127".as_ptr(),
                    src.binding,
                );
                continue;
            };
            // A wrapped base index could address another binding's storage.
            let Some(total) = layout.total.checked_add(src.count) else {
                free(p.cast());
                return OUT_OF_HOST_MEMORY;
            };
            let dynamic = matches!(src.ty, DYNAMIC_UNIFORM | DYNAMIC_STORAGE);
            let fixed =
                matches!(src.ty, SAMPLER | COMBINED_IMAGE_SAMPLER) && !src.immutable.is_null();
            immutable |= fixed;
            *index = layout.count as i8;
            layout.bindings[layout.count as usize] = Binding {
                binding: src.binding,
                count: src.count,
                base: layout.total,
                ty: src.ty,
                stages: src.stages,
                dynamic: if dynamic { layout.dynamic as i32 } else { -1 },
                immutable: i32::from(fixed),
            };
            if dynamic {
                layout.dynamic += src.count;
            }
            layout.total = total;
            layout.count += 1;
        }
        if layout.flags & PUSH_LAYOUT != 0 && (layout.total > 32 || layout.dynamic != 0) {
            free(p.cast());
            return FEATURE_NOT_PRESENT;
        }
        if immutable {
            layout.immutable = allocate(layout.total.max(1) as usize);
        }
        // All ignored binding numbers sort after the accepted prefix.
        let mut key = fold(layout.flags.into(), layout.count);
        for (b, &i) in layout.bindings[..layout.count as usize]
            .iter()
            .zip(order.iter())
        {
            for word in [b.binding, b.count, b.ty, b.stages, b.immutable as u32] {
                key = fold(key, word);
            }
            if b.immutable != 0 {
                for j in 0..b.count {
                    let object = sampler_object(*binding(i).immutable.add(j as usize));
                    objc_storeStrong(layout.immutable.add((b.base + j) as usize), object);
                    key = fold(key, object as u64);
                }
            }
        }
        layout.key = key;
        if layout.dynamic > 16 {
            dm_log(
                c"[dm] [vk] [RED] %u dynamic offsets in one set, over 16".as_ptr(),
                layout.dynamic,
            );
        }
        feo_vk_dsl_track(p);
        *out = p;
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_dsl_put(p: *mut Layout) {
    unsafe {
        if p.is_null() || (*p).refs.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        if !(*p).immutable.is_null() {
            for i in 0..(*p).total as usize {
                clear_strong((*p).immutable.add(i));
            }
            free((*p).immutable.cast());
        }
        free(p.cast());
    }
}

#[unsafe(export_name = "h_vkDestroyDescriptorSetLayout")]
unsafe extern "C" fn destroy_layout(_: Ptr, p: *mut Layout, _: Data) {
    unsafe {
        if !p.is_null() && feo_vk_dsl_untrack(p) != 0 {
            feo_vk_dsl_put(p);
        }
    }
}

#[unsafe(export_name = "h_vkCreateDescriptorPool")]
unsafe extern "C" fn create_pool(_: Ptr, _: Data, _: Data, out: *mut *mut Pool) -> i32 {
    unsafe { *out = allocate(1) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_set_release_contents(raw: Ptr) {
    unsafe {
        let set = &*raw.cast::<Set>();
        for i in 0..(*set.layout).total as usize {
            let d = set.descriptors.add(i);
            clear_strong(&raw mut (*d).buffer);
            clear_strong(&raw mut (*d).texture);
            clear_strong(&raw mut (*d).sampler);
        }
        feo_vk_dsl_put(set.layout);
        free(set.descriptors.cast());
    }
}

unsafe fn free_set(set: *mut Set) -> bool {
    unsafe {
        if set.is_null() || feo_vk_set_untrack(set) == 0 {
            return false;
        }
        if (*set).prev.is_null() {
            (*(*set).pool).head = (*set).next;
        } else {
            (*(*set).prev).next = (*set).next;
        }
        if !(*set).next.is_null() {
            (*(*set).next).prev = (*set).prev;
        }
        feo_vk_set_release_contents(set.cast());
        free(set.cast());
        true
    }
}

#[unsafe(export_name = "h_vkResetDescriptorPool")]
unsafe extern "C" fn reset_pool(_: Ptr, pool: *mut Pool, _: u32) -> i32 {
    unsafe {
        // Teardown can have released all sets without visiting their pools.
        while free_set((*pool).head) {}
        (*pool).head = null_mut();
    }
    0
}

#[unsafe(export_name = "h_vkDestroyDescriptorPool")]
unsafe extern "C" fn destroy_pool(device: Ptr, pool: *mut Pool, _: Data) {
    if !pool.is_null() {
        unsafe {
            reset_pool(device, pool, 0);
            free(pool.cast());
        }
    }
}

#[unsafe(export_name = "h_vkAllocateDescriptorSets")]
unsafe extern "C" fn allocate_sets(_: Ptr, info: *const AllocateInfo, out: *mut *mut Set) -> i32 {
    unsafe {
        let info = &*info;
        for i in 0..info.count as usize {
            let layout = *info.layouts.add(i);
            let p = allocate::<Set>(1);
            let set = &mut *p;
            set.descriptors = allocate((*layout).total.max(1) as usize);
            (*layout).refs.fetch_add(1, Ordering::SeqCst);
            set.layout = layout;
            set.pool = info.pool;
            set.next = (*info.pool).head;
            if !set.next.is_null() {
                (*set.next).prev = p;
            }
            (*info.pool).head = p;
            feo_vk_set_track(p);
            set.generation = feo_vk_next_set_gen();
            if !(*layout).immutable.is_null() {
                for j in 0..(*layout).total as usize {
                    let sampler = *(*layout).immutable.add(j);
                    if !sampler.is_null() {
                        objc_storeStrong(&raw mut (*set.descriptors.add(j)).sampler, sampler);
                    }
                }
            }
            *out.add(i) = p;
        }
    }
    0
}

#[unsafe(export_name = "h_vkFreeDescriptorSets")]
unsafe extern "C" fn free_sets(_: Ptr, _: *mut Pool, count: u32, sets: *const *mut Set) -> i32 {
    for i in 0..count as usize {
        unsafe { free_set(*sets.add(i)) };
    }
    0
}

struct Slot {
    descriptor: *mut Descriptor,
    // A non-null slot address denotes an immutable binding, even when the
    // actual sampler in that slot is nil.
    immutable: *const Ptr,
}

// An update may span successive bindings, including zero-sized ones.
unsafe fn element(set: *mut Set, binding: u32, mut elem: u32) -> Option<Slot> {
    unsafe {
        let layout = &*(*set).layout;
        let index = layout.index.get(binding as usize).copied().unwrap_or(-1);
        if index < 0 {
            red_once!(
                c"[dm] [vk] [RED] write descriptor: binding %u not in the layout",
                binding
            );
            return None;
        }
        for b in &layout.bindings[index as usize..layout.count as usize] {
            if elem < b.count {
                let offset = (b.base + elem) as usize;
                return Some(Slot {
                    descriptor: (*set).descriptors.add(offset),
                    immutable: if b.immutable != 0 {
                        layout.immutable.add(offset)
                    } else {
                        ptr::null()
                    },
                });
            }
            elem -= b.count;
        }
        red_once!(
            c"[dm] [vk] [RED] write descriptor past the end of the layout (binding %u)",
            binding
        );
        None
    }
}

impl Slot {
    unsafe fn copy_from(&self, src: Slot) {
        unsafe {
            let d = self.descriptor;
            let s = src.descriptor;
            objc_storeStrong(&raw mut (*d).buffer, (*s).buffer);
            (*d).offset = (*s).offset;
            objc_storeStrong(&raw mut (*d).texture, (*s).texture);
            if self.immutable.is_null() {
                objc_storeStrong(&raw mut (*d).sampler, (*s).sampler);
            }
        }
    }

    // Templates can supply custom strides. Read only fields used by the
    // descriptor type, including for partial or unaligned template records.
    unsafe fn write(&self, ty: u32, data: Data) {
        unsafe {
            let d = self.descriptor;
            if !self.immutable.is_null() {
                objc_storeStrong(&raw mut (*d).sampler, *self.immutable);
            }
            match ty {
                SAMPLER
                | COMBINED_IMAGE_SAMPLER
                | SAMPLED_IMAGE
                | STORAGE_IMAGE
                | INPUT_ATTACHMENT => {
                    let p = data.cast::<ImageInfo>();
                    if ty != SAMPLER {
                        let view = (&raw const (*p).view).read_unaligned();
                        let texture = view.as_ref().copied().unwrap_or(null_mut());
                        objc_storeStrong(&raw mut (*d).texture, texture);
                    }
                    if matches!(ty, SAMPLER | COMBINED_IMAGE_SAMPLER) && self.immutable.is_null() {
                        let sampler = (&raw const (*p).sampler).read_unaligned();
                        objc_storeStrong(&raw mut (*d).sampler, sampler_object(sampler));
                    }
                }
                UNIFORM_TEXEL | STORAGE_TEXEL => {
                    let view = data.cast::<Ptr>().read_unaligned();
                    let texture = if view.is_null() {
                        null_mut()
                    } else {
                        feo_vk_descriptor_texture(view)
                    };
                    objc_storeStrong(&raw mut (*d).texture, texture);
                }
                UNIFORM_BUFFER | STORAGE_BUFFER | DYNAMIC_UNIFORM | DYNAMIC_STORAGE => {
                    let p = data.cast::<BufferInfo>();
                    let buffer = (&raw const (*p).buffer).read_unaligned();
                    let (object, offset) = if let Some(b) = buffer.as_ref() {
                        let object = if b.memory.is_null() {
                            null_mut()
                        } else {
                            feo_vk_descriptor_buffer(b.memory)
                        };
                        (
                            object,
                            b.offset
                                .wrapping_add((&raw const (*p).offset).read_unaligned()),
                        )
                    } else {
                        (null_mut(), 0)
                    };
                    objc_storeStrong(&raw mut (*d).buffer, object);
                    (*d).offset = offset;
                }
                _ => red_once!(
                    c"[dm] [vk] [RED] descriptor type %d not implemented",
                    ty as i32
                ),
            }
        }
    }
}

unsafe fn write_descriptors(set: *mut Set, w: &Write) {
    unsafe {
        for i in 0..w.count {
            let Some(slot) = element(set, w.binding, w.first.wrapping_add(i)) else {
                break;
            };
            let i = i as usize;
            let data = match w.ty {
                UNIFORM_BUFFER | STORAGE_BUFFER | DYNAMIC_UNIFORM | DYNAMIC_STORAGE => {
                    w.buffers.add(i).cast()
                }
                UNIFORM_TEXEL | STORAGE_TEXEL => w.views.add(i).cast(),
                SAMPLER
                | COMBINED_IMAGE_SAMPLER
                | SAMPLED_IMAGE
                | STORAGE_IMAGE
                | INPUT_ATTACHMENT => w.images.wrapping_add(i).cast(),
                _ => ptr::null(),
            };
            slot.write(w.ty, data);
        }
    }
}

// Push commands use the supplied snapshot, ignoring VkWriteDescriptorSet::dstSet.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_write_descriptors(set: Ptr, write: Data) {
    unsafe { write_descriptors(set.cast(), &*write.cast()) }
}

#[unsafe(export_name = "h_vkUpdateDescriptorSets")]
unsafe extern "C" fn update_sets(
    _: Ptr,
    nw: u32,
    writes: *const Write,
    nc: u32,
    copies: *const CopyInfo,
) {
    unsafe {
        for i in 0..nw as usize {
            let w = &*writes.add(i);
            write_descriptors(w.set, w);
        }
        for i in 0..nc as usize {
            let c = &*copies.add(i);
            for j in 0..c.count {
                let src = element(c.src, c.src_binding, c.src_first.wrapping_add(j));
                let dst = element(c.dst, c.dst_binding, c.dst_first.wrapping_add(j));
                if let (Some(src), Some(dst)) = (src, dst) {
                    dst.copy_from(src);
                }
            }
        }
        // Replay caches use a fresh generation for each destination, even
        // repeated destinations and writes that stopped at an invalid slot.
        for i in 0..nw as usize {
            let set = (*writes.add(i)).set;
            if !set.is_null() {
                (*set).generation = feo_vk_next_set_gen();
            }
        }
        for i in 0..nc as usize {
            let set = (*copies.add(i)).dst;
            if !set.is_null() {
                (*set).generation = feo_vk_next_set_gen();
            }
        }
    }
}

#[unsafe(export_name = "h_vkCreateDescriptorUpdateTemplate")]
unsafe extern "C" fn create_template(
    _: Ptr,
    info: *const TemplateInfo,
    _: Data,
    out: *mut *mut Template,
) -> i32 {
    unsafe {
        let info = &*info;
        let size = size_of::<Template>() + size_of::<TemplateEntry>() * info.count as usize;
        let t = allocate::<u8>(size).cast::<Template>();
        (*t).count = info.count;
        if info.ty == PUSH_TEMPLATE {
            (*t).bind_point = info.bind_point;
        }
        if info.count != 0 {
            ptr::copy_nonoverlapping(info.entries, t.add(1).cast(), info.count as usize);
        }
        *out = t;
    }
    0
}

#[unsafe(export_name = "h_vkDestroyDescriptorUpdateTemplate")]
unsafe extern "C" fn destroy_template(_: Ptr, t: *mut Template, _: Data) {
    unsafe { free(t.cast()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_write_template(set: Ptr, template: Ptr, data: Data) {
    unsafe {
        let t = template.cast::<Template>();
        let entries = t.add(1).cast::<TemplateEntry>();
        for i in 0..(*t).count as usize {
            let entry = &*entries.add(i);
            for j in 0..entry.count {
                let Some(slot) = element(set.cast(), entry.binding, entry.first.wrapping_add(j))
                else {
                    break;
                };
                let offset = entry
                    .offset
                    .wrapping_add((j as usize).wrapping_mul(entry.stride));
                slot.write(entry.ty, data.wrapping_byte_add(offset));
            }
        }
    }
}

#[unsafe(export_name = "h_vkUpdateDescriptorSetWithTemplate")]
unsafe extern "C" fn update_template(_: Ptr, set: *mut Set, template: *mut Template, data: Data) {
    unsafe {
        feo_vk_write_template(set.cast(), template.cast(), data);
        (*set).generation = feo_vk_next_set_gen();
    }
}

#[unsafe(export_name = "h_vkCreatePipelineLayout")]
unsafe extern "C" fn create_pipeline_layout(
    _: Ptr,
    info: *const PipelineInfo,
    _: Data,
    out: *mut *mut Pipeline,
) -> i32 {
    unsafe {
        let info = &*info;
        let p = allocate::<Pipeline>(1);
        let pipeline = &mut *p;
        if info.count > 8 {
            dm_log(
                c"[dm] [vk] [RED] pipeline layout with %u sets, over 8".as_ptr(),
                info.count,
            );
        }
        pipeline.count = info.count.min(8);
        let mut ranges = 0u64;
        for i in 0..info.range_count as usize {
            let r = &*info.ranges.add(i);
            pipeline.push_size = pipeline.push_size.max(r.offset.wrapping_add(r.size));
            ranges ^= fold(fold(r.stages.into(), r.offset), r.size);
        }
        let mut key = fold(fold(info.flags.into(), info.range_count), ranges);
        for i in 0..pipeline.count as usize {
            let set = *info.layouts.add(i);
            pipeline.layouts[i] = set;
            let set_key = if let Some(layout) = set.as_ref() {
                layout.refs.fetch_add(1, Ordering::SeqCst);
                layout.key
            } else {
                0
            };
            key = fold(key, set_key);
            pipeline.compat[i] = key;
        }
        if pipeline.push_size > 256 {
            dm_log(
                c"[dm] [vk] [RED] push constant range %u bytes, over 256".as_ptr(),
                pipeline.push_size,
            );
            pipeline.push_size = 256;
        }
        *out = p;
        0
    }
}

#[unsafe(export_name = "h_vkDestroyPipelineLayout")]
unsafe extern "C" fn destroy_pipeline_layout(_: Ptr, p: *mut Pipeline, _: Data) {
    unsafe {
        if let Some(pipeline) = p.as_ref() {
            for &layout in &pipeline.layouts[..pipeline.count as usize] {
                feo_vk_dsl_put(layout);
            }
            free(p.cast());
        }
    }
}
