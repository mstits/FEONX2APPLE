//! Keep CommonCrypto and ARC object construction on the host. The Rust
//! shader cache publishes immutable metadata, including the library handles.
use anyhow::{Context, Result};

const BRIDGE: &str = r#"typedef struct vk_rt_mod vk_rt_mod;
struct VkShaderModule_T { const shinfo *si; vk_rt_mod *rt; __strong id<MTLFunction> fn, fn_d; char key[17]; int tried_d; };
_Static_assert(sizeof(struct VkShaderModule_T) == 56 && offsetof(struct VkShaderModule_T, key) == 32 &&
    sizeof(VkShaderModuleCreateInfo) == 40 && sizeof(vk_spirv_entry) == 120 && sizeof(vk_spirv_result) == 272,
    "Vulkan shader module ABI");
extern void feo_vk_shader_teardown(void);
static void vk_rt_teardown(void) { feo_vk_shader_teardown(); }
void feo_vk_shader_key(const void *data, size_t len, char key[17]) {
    uint8_t hash[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(data, (CC_LONG)len, hash);
    for (int i = 0; i < 8; i++) snprintf(key + 2 * i, 3, "%02x", hash[i]);
}
void *feo_vk_shader_compile(const char *src, char errbuf[256]) {
    @autoreleasepool {
        NSError *err = nil;
        NSString *msl = [NSString stringWithUTF8String:src];
        id<MTLLibrary> lib = msl ? [g_dev newLibraryWithSource:msl options:rt_compile_options() error:&err] : nil;
        if (!lib) strlcpy(errbuf, err ? err.localizedDescription.UTF8String : "Metal compile failed", 256);
        return (__bridge_retained void *)lib;
    }
}
extern void *feo_vk_shader_library(const vk_rt_mod *, const shinfo *, int);
extern const shinfo *feo_vk_shader_entry(VkShaderModule, const shinfo *, int, const char *, uint32_t);
static const shinfo *shader_entry(VkShaderModule m, const VkPipelineShaderStageCreateInfo *stage) {
    if (!m->si || !m->si->entry[0]) return m->si;
    return feo_vk_shader_entry(m, g_sh, g_nsh, stage->pName, stage->stage);
}
static id<MTLLibrary> shader_lib(VkShaderModule m, const shinfo *s) {
    return m->rt ? (__bridge id<MTLLibrary>)feo_vk_shader_library(m->rt, s, 0) : g_lib;
}
static id<MTLFunction> rt_dual_function(vk_rt_mod *rt, const shinfo *s, id<MTLLibrary> *out_lib) {
    id<MTLLibrary> lib = (__bridge id<MTLLibrary>)feo_vk_shader_library(rt, s, 1);
    if (!lib) return nil;
    if (out_lib) *out_lib = lib;
    return [lib newFunctionWithName:[NSString stringWithFormat:@"vk_%s_d", s->entry[0] ? s->metal : s->key]];
}
"#;

const HANDLERS: &str = r#"void *feo_vk_shader_init(void) { dev_init(); return (__bridge void *)g_lib; }
const shinfo *feo_vk_shader_offline(const char *key) { return sh_find(key); }
void feo_vk_shader_function(VkShaderModule m, void *library) {
    @autoreleasepool {
        m->fn = [(__bridge id<MTLLibrary>)library newFunctionWithName:[NSString stringWithFormat:@"vk_%s", m->key]];
    }
}
void feo_vk_shader_track(VkShaderModule m, int ready) {
    if (ready) OLOG("CreateShaderModule %s", m->key);
    vk_live_add(m, dtor_shmod);
}
void feo_vk_shader_drop(VkShaderModule m) { if (vk_live_del(m)) dtor_shmod(m); }
VKB_RUST(vkCreateShaderModule, VkResult, VkDevice d, const VkShaderModuleCreateInfo *ci, const VkAllocationCallbacks *a, VkShaderModule *out);
VKB_RUST(vkDestroyShaderModule, void, VkDevice d, VkShaderModule m, const VkAllocationCallbacks *a);
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (first, after, replacement) in [
        (
            "typedef struct {\n    shinfo info;",
            "static MTLCompileOptions *rt_compile_options",
            "",
        ),
        (
            "static vk_rt_mod *rt_mod_find_locked",
            "static const char *shader_metal_key",
            BRIDGE,
        ),
        (
            "static id<MTLLibrary> shader_lib(VkShaderModule m, const shinfo *s) {\n    if",
            "static id<MTLFunction> shader_function",
            "",
        ),
        (
            "// DM_VK_CAPTURE=",
            "// Pipeline caches hold nothing",
            HANDLERS,
        ),
    ] {
        let start = text
            .find(first)
            .with_context(|| format!("Missing Vulkan shader marker {first}"))?;
        let end = start
            + text[start..]
                .find(after)
                .with_context(|| format!("Missing Vulkan shader boundary {after}"))?;
        text.replace_range(start..end, replacement);
    }
    Ok(())
}
