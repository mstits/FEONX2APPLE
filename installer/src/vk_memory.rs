//! Metal owns the ARC fields and provides a shared-storage buffer on demand.
//! Keep replay's published-buffer fast path inline in the Objective-C caller.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"_Static_assert(sizeof(struct VkDeviceMemory_T) == 32 &&
               __builtin_offsetof(struct VkDeviceMemory_T, buf) == 16 &&
               __builtin_offsetof(struct VkDeviceMemory_T, raw) == 24 &&
               sizeof(struct VkBuffer_T) == 32 && sizeof(struct VkBufferView_T) == 40 &&
               __builtin_offsetof(struct VkBufferView_T, tex) == 32, "Vulkan memory handles");
_Static_assert(sizeof(VkMemoryAllocateInfo) == 32 && sizeof(VkMemoryRequirements) == 24 &&
               sizeof(VkBufferMemoryRequirementsInfo2) == 24 && sizeof(VkMemoryRequirements2) == 40 &&
               sizeof(VkBindBufferMemoryInfo) == 40 && sizeof(VkBufferCreateInfo) == 56 &&
               __builtin_offsetof(VkBufferCreateInfo, size) == 24 &&
               __builtin_offsetof(VkBufferCreateInfo, usage) == 32 &&
               sizeof(VkBufferViewCreateInfo) == 56 &&
               __builtin_offsetof(VkBufferViewCreateInfo, offset) == 40, "Vulkan memory ABI");

extern void *feo_vk_mem_buf(VkDeviceMemory);
extern void *feo_vk_bview_tex(VkBufferView);
static inline id<MTLBuffer> mem_buf(VkDeviceMemory m) {
    void *raw = atomic_load_explicit(&m->raw, memory_order_acquire);
    return (__bridge id<MTLBuffer>)(raw ? raw : feo_vk_mem_buf(m));
}
static inline id<MTLTexture> bview_tex(VkBufferView v) {
    return (__bridge id<MTLTexture>)feo_vk_bview_tex(v);
}

void feo_vk_memory_track(VkDeviceMemory m) {
    vk_live_add(m, dtor_mem);
    OLOG("AllocateMemory %p %llu bytes type %u", (void *)m, (unsigned long long)m->size, m->type);
}
void feo_vk_bview_track(VkBufferView v) { vk_live_add(v, dtor_bview); }
int feo_vk_memory_untrack(void *handle) { return vk_live_del(handle); }
void feo_vk_memory_drop(VkDeviceMemory m) { dtor_mem(m); }
void feo_vk_bview_drop(VkBufferView v) { dtor_bview(v); }
void *feo_vk_memory_mutex(void) { return &g_mem_mu; }
void feo_vk_memory_account(uint64_t delta) { g_mem_bytes += delta; }

void *feo_vk_new_shared_buffer(VkDeviceMemory m, NSUInteger length) {
    m->buf = [g_dev newBufferWithLength:length options:MTLResourceStorageModeShared];
    return (__bridge void *)m->buf;
}
int feo_vk_memory_contents(VkDeviceMemory m, void **base) {
    // The contents getter returns an inner pointer. Bound ARC's autorelease
    // lifetime even on guest threads with no enclosing autorelease pool.
    @autoreleasepool {
        id<MTLBuffer> b = mem_buf(m);
        if (!b) return 0;
        *base = b.contents;
        return 1;
    }
}
void *feo_vk_new_texel_buffer(VkBufferView v, void *buffer, NSUInteger width, NSUInteger offset, NSUInteger bytes) {
    MTLTextureDescriptor *td = [MTLTextureDescriptor textureBufferDescriptorWithPixelFormat:v->f->pf width:width
                                    resourceOptions:MTLResourceStorageModeShared usage:MTLTextureUsageShaderRead];
    v->tex = [(__bridge id<MTLBuffer>)buffer newTextureWithDescriptor:td offset:offset bytesPerRow:bytes];
    return (__bridge void *)v->tex;
}

"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let start = text
        .find("static id<MTLBuffer> mem_buf(VkDeviceMemory m) {")
        .context("Missing Vulkan memory implementation")?;
    let end = text[start..]
        .find("// ---------- Images, views, samplers")
        .context("Missing Vulkan memory end")?
        + start;
    let mut replacement = String::from(BRIDGE);
    let mut counts = [0, 0];
    for line in text[start..end].lines() {
        let signature = if let Some(rest) = line.strip_prefix("VK(") {
            replacement.push_str("VK_RUST(");
            counts[0] += 1;
            rest
        } else if let Some(rest) = line.strip_prefix("VKB(") {
            replacement.push_str("VKB_RUST(");
            counts[1] += 1;
            rest
        } else {
            continue;
        };
        let (args, _) = signature
            .split_once(" {")
            .context("Malformed Vulkan memory function")?;
        replacement.push_str(args);
        replacement.push_str(";\n");
    }
    ensure!(counts == [10, 4], "Unexpected Vulkan memory registrations");
    replacement.push('\n');
    text.replace_range(start..end, &replacement);
    Ok(())
}
