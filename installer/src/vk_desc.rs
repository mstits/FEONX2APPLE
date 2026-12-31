//! Descriptor handles are shared with pipeline creation, command recording,
//! replay and teardown. Keep their concrete layouts checked on both sides.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"
#define DESC_SIZE(t, n) _Static_assert(sizeof(t) == (n), #t " ABI")
#define DESC_OFFSET(t, f, n) _Static_assert(__builtin_offsetof(t, f) == (n), #t "." #f " ABI")
DESC_SIZE(lbind, 28);
DESC_SIZE(struct VkDescriptorSetLayout_T, 1960);
DESC_OFFSET(struct VkDescriptorSetLayout_T, key, 24);
DESC_OFFSET(struct VkDescriptorSetLayout_T, b, 32);
DESC_OFFSET(struct VkDescriptorSetLayout_T, idx, 1824);
DESC_OFFSET(struct VkDescriptorSetLayout_T, imm, 1952);
DESC_SIZE(desc_t, 32);
DESC_OFFSET(desc_t, smp, 24);
DESC_SIZE(struct VkDescriptorSet_T, 48);
DESC_OFFSET(struct VkDescriptorSet_T, gen, 40);
DESC_SIZE(struct VkDescriptorPool_T, 8);
DESC_SIZE(struct VkPipelineLayout_T, 136);
DESC_SIZE(struct VkDescriptorUpdateTemplate_T, 8);
DESC_OFFSET(struct VkBuffer_T, mem, 16);
DESC_OFFSET(struct VkBuffer_T, off, 24);
DESC_OFFSET(struct VkSampler_T, ref, 8);
DESC_OFFSET(struct VkImageView_T, tex, 0);
DESC_SIZE(VkDescriptorSetLayoutCreateInfo, 32);
DESC_SIZE(VkDescriptorSetLayoutBinding, 24);
DESC_SIZE(VkDescriptorSetAllocateInfo, 40);
DESC_SIZE(VkDescriptorImageInfo, 24);
DESC_SIZE(VkDescriptorBufferInfo, 24);
DESC_SIZE(VkWriteDescriptorSet, 64);
DESC_SIZE(VkCopyDescriptorSet, 56);
DESC_SIZE(VkDescriptorUpdateTemplateEntry, 32);
DESC_OFFSET(VkDescriptorUpdateTemplateCreateInfo, pipelineBindPoint, 48);
DESC_SIZE(VkPipelineLayoutCreateInfo, 48);
DESC_SIZE(VkPushConstantRange, 12);
_Static_assert(MAXB == 64 && MAX_PUSH_DESCRIPTORS == 32, "Descriptor limits");
#undef DESC_SIZE
#undef DESC_OFFSET

extern void feo_vk_dsl_put(VkDescriptorSetLayout);
extern void feo_vk_set_release_contents(VkDescriptorSet);
extern void feo_vk_write_descriptors(VkDescriptorSet, const VkWriteDescriptorSet *);
extern void feo_vk_write_template(VkDescriptorSet, VkDescriptorUpdateTemplate, const void *);
static void dsl_put(VkDescriptorSetLayout l) { feo_vk_dsl_put(l); }

void feo_vk_dsl_track(VkDescriptorSetLayout l) { vk_live_add(l, dtor_dsl); }
int feo_vk_dsl_untrack(VkDescriptorSetLayout l) { return vk_live_del(l); }
uint64_t feo_vk_next_set_gen(void) { return ++g_set_gen; }
void *feo_vk_descriptor_buffer(VkDeviceMemory m) { return (__bridge void *)mem_buf(m); }
void *feo_vk_descriptor_texture(VkBufferView v) { return (__bridge void *)bview_tex(v); }

// Shared with teardown. Remove under the same lock as lookup so a repeated
// free after pool reset never needs to dereference a stale handle.
static pthread_mutex_t g_sets_mu = PTHREAD_MUTEX_INITIALIZER;
static CFMutableSetRef g_sets;
void feo_vk_set_track(VkDescriptorSet s) {
    pthread_mutex_lock(&g_sets_mu);
    if (!g_sets) g_sets = CFSetCreateMutable(NULL, 0, NULL);
    CFSetAddValue(g_sets, s);
    pthread_mutex_unlock(&g_sets_mu);
}
int feo_vk_set_untrack(VkDescriptorSet s) {
    pthread_mutex_lock(&g_sets_mu);
    int had = g_sets && CFSetContainsValue(g_sets, s);
    if (had) CFSetRemoveValue(g_sets, s);
    pthread_mutex_unlock(&g_sets_mu);
    return had;
}

"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let start = text
        .find("static uint64_t layout_hash(")
        .context("Missing Vulkan descriptor helpers")?;
    let end = text[start..]
        .find("// ---------- Render passes, framebuffers")
        .context("Missing Vulkan descriptor end")?
        + start;
    let mut bridge = String::from(BRIDGE);
    let mut entries = 0;
    for vk in text[start..end]
        .lines()
        .filter_map(|line| line.strip_prefix("VK("))
    {
        let (signature, _) = vk
            .split_once(" {")
            .context("Malformed Vulkan descriptor entry")?;
        bridge.push_str("VK_RUST(");
        bridge.push_str(signature);
        bridge.push_str(";\n");
        entries += 1;
    }
    ensure!(entries == 13, "Expected 13 Vulkan descriptor functions");
    bridge.push('\n');
    text.replace_range(start..end, &bridge);
    Ok(())
}
