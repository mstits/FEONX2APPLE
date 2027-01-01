// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Vulkan instance, device and VI capability reporting. The host owns the
// dispatchable handles and initializes Metal lazily. Vulkan callers supply
// aligned buffers of the declared capacities and valid, terminated pNext
// chains. Write only requested payloads, preserving all extension headers.
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

type Handle = *mut c_void;
type Input = *const c_void;
type Text = *const c_char;
const SUCCESS: i32 = 0;
const INCOMPLETE: i32 = 5;
const LAYER_NOT_PRESENT: i32 = -6;
const API_1_1: u32 = (1 << 22) | (1 << 12);
const VI_LAYER: &CStr = c"VK_LAYER_NN_vi_swapchain";

unsafe extern "C" {
    fn feo_vk_instance(log: i32) -> Handle;
    fn feo_vk_physical_device() -> Handle;
    fn feo_vk_queue() -> Handle;
    fn feo_vk_viewports() -> u32;
    fn feo_vk_timestamps(init: i32) -> i32;
    fn dm_sdk_ounce() -> i32;
    fn dm_vi_docked_res(w: *mut i32, h: *mut i32) -> i32;
    fn dm_opmode() -> i32;
    fn dm_log(format: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn free(p: Handle);
    fn snprintf(out: *mut c_char, len: usize, fmt: Text, ...) -> i32;
}

#[repr(C)]
struct Header {
    kind: u32,
    next: *mut Header,
}

#[repr(C)]
struct Report<T> {
    header: Header,
    value: T,
}

#[repr(C)]
struct Extension {
    name: [u8; 256],
    spec_version: u32,
}

#[repr(C)]
struct Layer {
    name: [u8; 256],
    spec_version: u32,
    implementation_version: u32,
    description: [u8; 256],
}

const fn name(text: &CStr) -> [u8; 256] {
    let mut field = [0; 256];
    let bytes = text.to_bytes_with_nul();
    let mut i = 0;
    while i < bytes.len() {
        field[i] = bytes[i];
        i += 1;
    }
    field
}

const fn extension(text: &CStr, spec_version: u32) -> Extension {
    Extension {
        name: name(text),
        spec_version,
    }
}

static INSTANCE_EXTENSIONS: [Extension; 4] = [
    extension(c"VK_KHR_surface", 1),
    extension(c"VK_NN_vi_surface", 1),
    extension(c"VK_KHR_get_physical_device_properties2", 1),
    extension(c"VK_KHR_get_surface_capabilities2", 1),
];
static DEVICE_EXTENSIONS: [Extension; 10] = [
    extension(c"VK_KHR_swapchain", 1),
    extension(c"VK_KHR_descriptor_update_template", 1),
    extension(c"VK_KHR_maintenance1", 1),
    extension(c"VK_KHR_get_memory_requirements2", 1),
    extension(c"VK_KHR_dedicated_allocation", 1),
    extension(c"VK_KHR_bind_memory2", 1),
    extension(c"VK_EXT_extended_dynamic_state", 1),
    extension(c"VK_EXT_4444_formats", 1),
    extension(c"VK_KHR_image_format_list", 1),
    extension(c"VK_KHR_push_descriptor", 2),
];
static INSTANCE_LAYERS: [Layer; 1] = [Layer {
    name: name(VI_LAYER),
    spec_version: API_1_1,
    implementation_version: 1,
    description: name(c"Nintendo VI swapchain layer"),
}];

// A count-only query never reads the caller's count. Truncation reports
// the number actually written. This also handles zero-capacity queries.
unsafe fn enumerate<T>(n: *mut u32, out: *mut T, items: &[T]) -> i32 {
    let total = items.len() as u32;
    unsafe {
        if out.is_null() {
            n.write(total);
            return SUCCESS;
        }
        let count = n.read().min(total);
        ptr::copy_nonoverlapping(items.as_ptr(), out, count as usize);
        n.write(count);
        if count < total { INCOMPLETE } else { SUCCESS }
    }
}

unsafe fn extensions(layer: Text, n: *mut u32, out: *mut Extension, items: &[Extension]) -> i32 {
    unsafe {
        if layer.is_null() {
            return enumerate(n, out, items);
        }
        n.write(0);
        if CStr::from_ptr(layer) == VI_LAYER {
            SUCCESS
        } else {
            LAYER_NOT_PRESENT
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkEnumerateInstanceVersion(out: *mut u32) -> i32 {
    unsafe { out.write(API_1_1) };
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkEnumerateInstanceLayerProperties(n: *mut u32, out: *mut Layer) -> i32 {
    unsafe { enumerate(n, out, &INSTANCE_LAYERS) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkEnumerateDeviceLayerProperties(
    _: Handle,
    n: *mut u32,
    _: *mut Layer,
) -> i32 {
    unsafe { n.write(0) };
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkEnumerateInstanceExtensionProperties(
    layer: Text,
    n: *mut u32,
    out: *mut Extension,
) -> i32 {
    unsafe { extensions(layer, n, out, &INSTANCE_EXTENSIONS) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkEnumerateDeviceExtensionProperties(
    _: Handle,
    layer: Text,
    n: *mut u32,
    out: *mut Extension,
) -> i32 {
    unsafe { extensions(layer, n, out, &DEVICE_EXTENSIONS) }
}

#[repr(C)]
struct Application {
    header: Header,
    name: Text,
    version: u32,
    engine_name: Text,
    engine_version: u32,
    api: u32,
}
#[repr(C)]
struct InstanceInfo {
    header: Header,
    flags: u32,
    application: *const Application,
    layer_count: u32,
    layers: *const Text,
    extension_count: u32,
    extensions: *const Text,
}

#[repr(C)]
struct QueueCreateInfo {
    header: Header,
    flags: u32,
    family: u32,
    count: u32,
    priorities: *const f32,
}
#[repr(C)]
struct DeviceInfo {
    header: Header,
    flags: u32,
    queue_info_count: u32,
    queue_infos: *const QueueCreateInfo,
    layer_count: u32,
    layers: *const Text,
    extension_count: u32,
    extensions: *const Text,
    features: Input,
}

fn or_dash(p: Text) -> Text {
    if p.is_null() { c"-".as_ptr() } else { p }
}

unsafe fn join_names(names: *const Text, count: u32, buf: &mut [c_char; 512]) -> Text {
    if count == 0 {
        return c"none".as_ptr();
    }
    let mut used = 0;
    for i in 0..count {
        if used + 2 >= buf.len() {
            break;
        }
        let format = if i == 0 { c"%s" } else { c" %s" };
        let written = unsafe {
            snprintf(
                buf.as_mut_ptr().add(used),
                buf.len() - used,
                format.as_ptr(),
                *names.add(i as usize),
            )
        };
        if written < 0 {
            break;
        }
        used += written as usize;
    }
    buf.as_ptr()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateInstance(
    ci: *const InstanceInfo,
    _: Input,
    out: *mut Handle,
) -> i32 {
    unsafe {
        let instance = feo_vk_instance(i32::from(!getenv(c"DM_VK_LOG".as_ptr()).is_null()));
        let mut buf = [0; 512];
        let ext = join_names((*ci).extensions, (*ci).extension_count, &mut buf);
        let app = (*ci).application;
        let (name, engine, api) = if app.is_null() {
            (ptr::null(), ptr::null(), 0)
        } else {
            ((*app).name, (*app).engine_name, (*app).api)
        };
        dm_log(c"[dm] [vk] CreateInstance: application %s, engine %s, API %u.%u; extensions %s; %u layers".as_ptr(),
            or_dash(name), or_dash(engine), (api >> 22) & 0x7f, (api >> 12) & 0x3ff, ext, (*ci).layer_count);
        out.write(instance);
    }
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyInstance(_: Handle, _: Input) {}

unsafe extern "C-unwind" {
    fn feo_vk_device() -> Handle;
}

// Metal initialization still runs on the VKB_RUST host stack.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn h_vkCreateDevice(
    _: Handle,
    ci: *const DeviceInfo,
    _: Input,
    out: *mut Handle,
) -> i32 {
    unsafe {
        let device = feo_vk_device();
        let mut buf = [0; 512];
        let ext = join_names((*ci).extensions, (*ci).extension_count, &mut buf);
        let mut queues = 0u32;
        for i in 0..(*ci).queue_info_count as usize {
            queues = queues.wrapping_add((*(*ci).queue_infos.add(i)).count);
        }
        dm_log(
            c"[dm] [vk] CreateDevice: %u queues; extensions %s".as_ptr(),
            queues,
            ext,
        );
        out.write(device);
    }
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyDevice(_: Handle, _: Input) {}

// VK_EXT_debug_report callbacks are tokens. The layer never invokes them.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateDebugReportCallbackEXT(
    _: Handle,
    _: Input,
    _: Input,
    out: *mut Handle,
) -> i32 {
    static NEXT: AtomicUsize = AtomicUsize::new(0x1001);
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    unsafe { out.write(ptr::without_provenance_mut(token)) };
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyDebugReportCallbackEXT(_: Handle, _: Handle, _: Input) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDebugReportMessageEXT(
    _: Handle,
    _: u32,
    _: u32,
    _: u64,
    _: usize,
    _: i32,
    layer: Text,
    message: Text,
) {
    unsafe {
        dm_log(
            c"[dm] [vk] debug report from the game: %s: %s".as_ptr(),
            or_dash(layer),
            or_dash(message),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkEnumeratePhysicalDevices(_: Handle, n: *mut u32, out: *mut Handle) -> i32 {
    unsafe { enumerate(n, out, &[feo_vk_physical_device()]) }
}

// Keep each Vulkan field beside its reported value. Explicit padding makes
// the complete representation deterministic, including the bytes cleared by
// the driver's memset. Copy the immutable template directly into guest memory.
macro_rules! report {
    ($name:ident, $initial:ident, $size:literal, { $($field:ident : $ty:ty = $value:expr,)* }) => {
        #[repr(C)]
        struct $name {
            $( $field: $ty, )*
        }
        const _: () = assert!(size_of::<$name>() == $size);
        const _: () = assert!(0 $( + size_of::<$ty>() )* == $size);
        const $initial: $name = $name { $( $field: $value, )* };
    };
}

// VkPhysicalDeviceLimits for the Tegra X1, constrained by the Metal backend.
report!(Limits, LIMITS, 504, {
    max_image_dimension_1d: u32 = 16384,
    max_image_dimension_2d: u32 = 16384,
    max_image_dimension_3d: u32 = 2048,
    max_image_dimension_cube: u32 = 16384,
    max_image_array_layers: u32 = 2048,
    max_texel_buffer_elements: u32 = 1 << 27,
    max_uniform_buffer_range: u32 = 65536,
    max_storage_buffer_range: u32 = 1 << 30,
    max_push_constants_size: u32 = 256,
    max_memory_allocation_count: u32 = 4096,
    max_sampler_allocation_count: u32 = 4000,
    pad: u32 = 0,
    buffer_image_granularity: u64 = 1024,
    sparse_address_space_size: u64 = 0,
    max_bound_descriptor_sets: u32 = 8,
    max_per_stage_descriptor_samplers: u32 = 16,
    max_per_stage_descriptor_uniform_buffers: u32 = 15,
    max_per_stage_descriptor_storage_buffers: u32 = 16,
    max_per_stage_descriptor_sampled_images: u32 = 31,
    max_per_stage_descriptor_storage_images: u32 = 8,
    max_per_stage_descriptor_input_attachments: u32 = 8,
    max_per_stage_resources: u32 = 128,
    max_descriptor_set_samplers: u32 = 4000,
    max_descriptor_set_uniform_buffers: u32 = 90,
    max_descriptor_set_uniform_buffers_dynamic: u32 = 15,
    max_descriptor_set_storage_buffers: u32 = 96,
    max_descriptor_set_storage_buffers_dynamic: u32 = 16,
    max_descriptor_set_sampled_images: u32 = 4096,
    max_descriptor_set_storage_images: u32 = 4096,
    max_descriptor_set_input_attachments: u32 = 8,
    max_vertex_input_attributes: u32 = 31,
    max_vertex_input_bindings: u32 = 14,
    max_vertex_input_attribute_offset: u32 = 2047,
    max_vertex_input_binding_stride: u32 = 2048,
    max_vertex_output_components: u32 = 128,
    tessellation_limits: [u32; 8] = [0; 8],
    geometry_limits: [u32; 5] = [0; 5],
    max_fragment_input_components: u32 = 128,
    max_fragment_output_attachments: u32 = 8,
    max_fragment_dual_src_attachments: u32 = 1,
    max_fragment_combined_output_resources: u32 = 16,
    max_compute_shared_memory_size: u32 = 32768,
    max_compute_work_group_count: [u32; 3] = [65535; 3],
    max_compute_work_group_invocations: u32 = 1024,
    max_compute_work_group_size: [u32; 3] = [1024, 1024, 64],
    sub_pixel_precision_bits: u32 = 8,
    sub_texel_precision_bits: u32 = 8,
    mipmap_precision_bits: u32 = 8,
    max_draw_indexed_index_value: u32 = u32::MAX,
    max_draw_indirect_count: u32 = u32::MAX,
    max_sampler_lod_bias: f32 = 15.0,
    max_sampler_anisotropy: f32 = 16.0,
    max_viewports: u32 = 1,
    max_viewport_dimensions: [u32; 2] = [16384; 2],
    viewport_bounds_range: [f32; 2] = [-32768.0, 32767.0],
    viewport_sub_pixel_bits: u32 = 8,
    viewport_pad: u32 = 0,
    min_memory_map_alignment: usize = 64,
    min_texel_buffer_offset_alignment: u64 = 256,
    min_uniform_buffer_offset_alignment: u64 = 256,
    min_storage_buffer_offset_alignment: u64 = 256,
    min_texel_offset: i32 = -8,
    max_texel_offset: u32 = 7,
    min_texel_gather_offset: i32 = -32,
    max_texel_gather_offset: u32 = 31,
    min_interpolation_offset: f32 = -0.5,
    max_interpolation_offset: f32 = 0.4375,
    sub_pixel_interpolation_offset_bits: u32 = 4,
    max_framebuffer_width: u32 = 16384,
    max_framebuffer_height: u32 = 16384,
    max_framebuffer_layers: u32 = 2048,
    framebuffer_sample_counts: [u32; 4] = [7; 4],
    max_color_attachments: u32 = 8,
    sampled_image_sample_counts: [u32; 4] = [7; 4],
    storage_image_sample_counts: u32 = 1,
    max_sample_mask_words: u32 = 1,
    timestamp_compute_and_graphics: u32 = 0,
    timestamp_period: f32 = 1.0,
    max_clip_distances: u32 = 8,
    max_cull_distances: u32 = 0,
    max_combined_clip_and_cull_distances: u32 = 8,
    discrete_queue_priorities: u32 = 2,
    point_size_range: [f32; 2] = [1.0, 511.0],
    line_width_range: [f32; 2] = [1.0; 2],
    point_size_granularity: f32 = 0.0625,
    line_width_granularity: f32 = 0.0,
    strict_lines: u32 = 1,
    standard_sample_locations: u32 = 1,
    sample_pad: u32 = 0,
    optimal_buffer_copy_offset_alignment: u64 = 256,
    // Metal accepts tightly packed texel rows when bufferRowLength is zero.
    optimal_buffer_copy_row_pitch_alignment: u64 = 1,
    non_coherent_atom_size: u64 = 64,
});

report!(Properties, PROPERTIES, 824, {
    api_version: u32 = API_1_1,
    driver_version: u32 = 1 << 22,
    vendor_id: u32 = 0x10de,
    device_id: u32 = 0x92ba,
    device_type: u32 = 1,
    device_name: [u8; 256] = name(c"NVIDIA Tegra X1 (nvgpu)"),
    pipeline_cache_uuid: [u8; 16] = [0; 16],
    pad: u32 = 0,
    limits: Limits = LIMITS,
    sparse_properties: [u32; 5] = [0; 5],
    tail: u32 = 0,
});

report!(Features, FEATURES, 220, {
    robust_buffer_access: u32 = 1,
    full_draw_index_uint32: u32 = 1,
    image_cube_array: u32 = 1,
    independent_blend: u32 = 1,
    geometry_shader: u32 = 0,
    tessellation_shader: u32 = 0,
    sample_rate_shading: u32 = 1,
    dual_src_blend: u32 = 1,
    logic_op: u32 = 0,
    multi_draw_indirect: u32 = 1,
    draw_indirect_first_instance: u32 = 1,
    depth_clamp: u32 = 1,
    depth_bias_clamp: u32 = 1,
    fill_mode_non_solid: u32 = 1,
    depth_bounds: u32 = 0,
    wide_lines: u32 = 0,
    large_points: u32 = 1,
    alpha_to_one: u32 = 0,
    multi_viewport: u32 = 0,
    sampler_anisotropy: u32 = 1,
    texture_compression_etc2: u32 = 1,
    texture_compression_astc_ldr: u32 = 1,
    texture_compression_bc: u32 = 1,
    occlusion_query_precise: u32 = 1,
    pipeline_statistics_query: u32 = 0,
    vertex_pipeline_stores_and_atomics: u32 = 0,
    fragment_stores_and_atomics: u32 = 1,
    shader_tessellation_and_geometry_point_size: u32 = 0,
    shader_image_gather_extended: u32 = 1,
    shader_storage_image_features: [u32; 4] = [0; 4],
    shader_dynamic_indexing: [u32; 4] = [0; 4],
    shader_clip_distance: u32 = 1,
    shader_cull_distance: u32 = 0,
    shader_float64: u32 = 0,
    shader_int64: u32 = 0,
    shader_int16: u32 = 0,
    shader_resource_residency: u32 = 0,
    shader_resource_min_lod: u32 = 1,
    sparse_features: [u32; 9] = [0; 9],
    variable_multisample_rate: u32 = 0,
    inherited_queries: u32 = 0,
});

#[derive(Clone, Copy)]
#[repr(C)]
struct MemoryHeap {
    size: u64,
    flags: u32,
    pad: u32,
}

report!(Memory, MEMORY, 520, {
    type_count: u32 = 3,
    // Three types on heap 0. Device-local, additionally host-visible and
    // coherent, and finally cached.
    types: [[u32; 2]; 32] = {
        let mut types = [[0; 2]; 32];
        types[0][0] = 1;
        types[1][0] = 1 | 2 | 4;
        types[2][0] = 1 | 2 | 4 | 8;
        types
    },
    heap_count: u32 = 1,
    heaps: [MemoryHeap; 16] = {
        let mut heaps = [MemoryHeap { size: 0, flags: 0, pad: 0 }; 16];
        heaps[0] = MemoryHeap { size: 3 << 30, flags: 1, pad: 0 };
        heaps
    },
});

const DEDICATED_REQUIREMENTS: u32 = 1_000_127_000;
const PUSH_DESCRIPTOR_PROPERTIES: u32 = 1_000_080_000;
const EXTENDED_DYNAMIC_STATE: u32 = 1_000_267_000;
const FORMATS_4444: u32 = 1_000_340_000;
const SYNCHRONIZATION_2: u32 = 1_000_314_007;
const DYNAMIC_RENDERING: u32 = 1_000_044_003;
const VULKAN_1_3: u32 = 53;

#[repr(C)]
struct Vulkan13 {
    header: Header,
    before_sync: [u32; 9],
    synchronization2: u32,
    compression_and_zero_init: [u32; 2],
    dynamic_rendering: u32,
    dot_product_and_maintenance: [u32; 2],
}

// Do not interpret unrelated extension payloads or rewrite sType/pNext.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_dedicated_req(mut node: *mut Header) {
    unsafe {
        while !node.is_null() {
            if (*node).kind == DEDICATED_REQUIREMENTS {
                (*node.cast::<Report<[u32; 2]>>()).value = [0; 2];
            }
            node = (*node).next;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceProperties(_: Handle, out: *mut Properties) {
    unsafe {
        out.write(PROPERTIES);
        (*out).limits.max_viewports = feo_vk_viewports();
        (*out).limits.timestamp_compute_and_graphics = u32::from(feo_vk_timestamps(0) != 0);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceProperties2(pd: Handle, out: *mut Report<Properties>) {
    unsafe {
        h_vkGetPhysicalDeviceProperties(pd, &raw mut (*out).value);
        let mut node = (*out).header.next;
        while !node.is_null() {
            if (*node).kind == PUSH_DESCRIPTOR_PROPERTIES {
                (*node.cast::<Report<u32>>()).value = 32;
            }
            node = (*node).next;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceFeatures(_: Handle, out: *mut Features) {
    unsafe {
        out.write(FEATURES);
        (*out).multi_viewport = u32::from(feo_vk_viewports() > 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceFeatures2(pd: Handle, out: *mut Report<Features>) {
    unsafe {
        h_vkGetPhysicalDeviceFeatures(pd, &raw mut (*out).value);
        let mut node = (*out).header.next;
        while !node.is_null() {
            match (*node).kind {
                EXTENDED_DYNAMIC_STATE | SYNCHRONIZATION_2 | DYNAMIC_RENDERING => {
                    (*node.cast::<Report<u32>>()).value = 1;
                }
                FORMATS_4444 => (*node.cast::<Report<[u32; 2]>>()).value = [1; 2],
                VULKAN_1_3 => {
                    let f = node.cast::<Vulkan13>();
                    (*f).synchronization2 = 1;
                    (*f).dynamic_rendering = 1;
                }
                _ => {}
            }
            node = (*node).next;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceMemoryProperties(_: Handle, out: *mut Memory) {
    unsafe { out.write(MEMORY) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceMemoryProperties2(pd: Handle, out: *mut Report<Memory>) {
    unsafe { h_vkGetPhysicalDeviceMemoryProperties(pd, &raw mut (*out).value) };
}

#[repr(C)]
struct QueueFamily {
    flags: u32,
    count: u32,
    timestamp_bits: u32,
    granularity: [u32; 3],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceQueueFamilyProperties(
    _: Handle,
    n: *mut u32,
    out: *mut QueueFamily,
) {
    unsafe {
        if out.is_null() {
            n.write(1);
        } else if n.read() != 0 {
            let timestamps = feo_vk_timestamps(1) != 0;
            n.write(1);
            out.write(QueueFamily {
                flags: 1 | 2 | 4, // graphics, compute, transfer
                count: 16,
                timestamp_bits: if timestamps { 64 } else { 0 },
                granularity: [1; 3],
            });
        }
    }
}

#[repr(C)]
struct QueueInfo {
    header: Header,
    flags: u32,
    family: u32,
    index: u32,
}

// All queue indices resolve to the same serial Metal queue.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetDeviceQueue(_: Handle, _: u32, _: u32, out: *mut Handle) {
    unsafe { out.write(feo_vk_queue()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetDeviceQueue2(_: Handle, info: *const QueueInfo, out: *mut Handle) {
    unsafe {
        out.write(if (*info).flags == 0 {
            feo_vk_queue()
        } else {
            ptr::null_mut()
        })
    };
}

#[repr(C)]
struct ViSurfaceInfo {
    header: Header,
    flags: u32,
    window: Handle,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateViSurfaceNN(
    _: Handle,
    ci: *const ViSurfaceInfo,
    _: Input,
    out: *mut Handle,
) -> i32 {
    unsafe {
        let size = size_of::<Handle>();
        let surface = calloc(1, size).cast::<Handle>();
        if surface.is_null() {
            dm_log(c"[dm] FATAL [vk] out of memory %zu".as_ptr(), size);
            std::process::abort();
        }
        surface.write((*ci).window);
        out.write(surface.cast());
        dm_log(
            c"[dm] [vk] CreateViSurfaceNN window %p".as_ptr(),
            (*ci).window,
        );
    }
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroySurfaceKHR(_: Handle, surface: Handle, _: Input) {
    unsafe { free(surface) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceSurfaceSupportKHR(
    _: Handle,
    family: u32,
    _: Handle,
    ok: *mut u32,
) -> i32 {
    unsafe { ok.write(u32::from(family == 0)) };
    SUCCESS
}

#[repr(C)]
struct SurfaceCaps {
    min_images: u32,
    max_images: u32,
    current_extent: [u32; 2],
    min_extent: [u32; 2],
    max_extent: [u32; 2],
    max_layers: u32,
    transforms: u32,
    current_transform: u32,
    composite_alpha: u32,
    usage: u32,
}

// Match the VI coordinates to avoid clipping the selected TV resolution.
fn surface_extent() -> [u32; 2] {
    let (mut w, mut h) = (0, 0);
    unsafe {
        if dm_sdk_ounce() != 0 && dm_vi_docked_res(&mut w, &mut h) != 0 {
            [w as u32, h as u32]
        } else if dm_opmode() != 0 || dm_sdk_ounce() != 0 {
            [1920, 1080]
        } else {
            [1280, 720]
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceSurfaceCapabilitiesKHR(
    _: Handle,
    _: Handle,
    out: *mut SurfaceCaps,
) -> i32 {
    let current_extent = surface_extent();
    unsafe {
        out.write(SurfaceCaps {
            min_images: 2,
            max_images: 4,
            current_extent,
            min_extent: [1; 2],
            max_extent: [1920.max(current_extent[0]), 1080.max(current_extent[1])],
            max_layers: 1,
            transforms: 1 | 0x100, // identity and inherit
            current_transform: 1,
            composite_alpha: 1,
            usage: 1 | 2 | 4 | 16, // transfer src/dst, sampled, color attachment
        });
    }
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceSurfaceCapabilities2KHR(
    pd: Handle,
    info: *const Report<Handle>,
    out: *mut Report<SurfaceCaps>,
) -> i32 {
    unsafe { h_vkGetPhysicalDeviceSurfaceCapabilitiesKHR(pd, (*info).value, &raw mut (*out).value) }
}

// VK_COLOR_SPACE_SRGB_NONLINEAR_KHR, in guest preference order.
type SurfaceFormat = [u32; 2];
const FORMATS: [SurfaceFormat; 4] = [
    [44, 0], // B8G8R8A8_UNORM
    [37, 0], // R8G8B8A8_UNORM
    [50, 0], // B8G8R8A8_SRGB
    [43, 0], // R8G8B8A8_SRGB
];

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceSurfaceFormatsKHR(
    _: Handle,
    _: Handle,
    n: *mut u32,
    out: *mut SurfaceFormat,
) -> i32 {
    unsafe { enumerate(n, out, &FORMATS) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceSurfaceFormats2KHR(
    _: Handle,
    _: *const Report<Handle>,
    n: *mut u32,
    out: *mut Report<SurfaceFormat>,
) -> i32 {
    unsafe {
        if out.is_null() {
            n.write(FORMATS.len() as u32);
            return SUCCESS;
        }
        let count = (n.read() as usize).min(FORMATS.len());
        for (i, format) in FORMATS[..count].iter().enumerate() {
            (*out.add(i)).value = *format;
        }
        n.write(count as u32);
        if count < FORMATS.len() {
            INCOMPLETE
        } else {
            SUCCESS
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceSurfacePresentModesKHR(
    _: Handle,
    _: Handle,
    n: *mut u32,
    out: *mut u32,
) -> i32 {
    // FIFO, mailbox.
    unsafe { enumerate(n, out, &[2, 1]) }
}
