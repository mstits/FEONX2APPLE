//! Pipeline creation and command replay share an argument buffer cache.
//! Check the shared fields before replacing their implementation.
use anyhow::{Context, Result};

const INIT: &str = r#"_Static_assert(ST_COUNT == 7 && ST_GEOM == 6 && ST_COMP == 2 && ST_TESS_CTRL == 4 &&
               MTLArgumentBuffersTier2 == 1 && MTLTextureUsageShaderWrite == 2 &&
               MTLResourceUsageRead == 1 && MTLResourceUsageWrite == 2 &&
               MTLRenderStageVertex == 1 && MTLRenderStageFragment == 2 && MTLRenderStageMesh == 16,
               "Vulkan binding stages");
_Static_assert(sizeof(abuf_t) == 104 && __builtin_offsetof(abuf_t, buf) == 48 &&
               __builtin_offsetof(abuf_t, ro) == 72 && __builtin_offsetof(struct VkPipeline_T, ab) == 640 &&
               __builtin_offsetof(struct VkPipeline_T, nab) == 2096 &&
               __builtin_offsetof(struct VkPipeline_T, compat) == 288, "Vulkan argument cache");
extern int feo_vk_ab_init(VkPipeline, int, void *, const shinfo *);
extern void feo_vk_ab_free(VkPipeline);
extern int feo_vk_argbuf_ok(const shinfo *, NSUInteger);
static int ab_init(VkPipeline p, int st, id<MTLFunction> fn, const shinfo *si) {
    return feo_vk_ab_init(p, st, (__bridge void *)fn, si);
}
#define ab_free feo_vk_ab_free
static int argbuf_ok(const shinfo *si) { return feo_vk_argbuf_ok(si, g_ab_tier); }
"#;

const REPLAY: &str = r#"_Static_assert(sizeof(replay_set) == 80 && __builtin_offsetof(rs_t, re) == 8 &&
               __builtin_offsetof(rs_t, ce) == 24 && __builtin_offsetof(rs_t, set) == 144 &&
               __builtin_offsetof(rs_t, cset) == 784 && __builtin_offsetof(rs_t, pc) == 2460 &&
               __builtin_offsetof(rs_t, sq) == 4256 && __builtin_offsetof(subq_t, v) == 0 &&
               __builtin_offsetof(rs_t, enc_id) == 4880, "Vulkan binding replay ABI");
void feo_vk_ab_backing(abuf_t *a, NSUInteger len, int arena) {
    if (arena) a->buf = vk_arena_alloc(a->buf_serial, len, &a->buf_off);
    else a->buf = [g_dev newBufferWithLength:len options:MTLResourceStorageModeShared];
}
extern int feo_vk_ab_encode(abuf_t *, VkDescriptorSet, const shinfo *, uint64_t);
extern void feo_vk_bind_res(rs_t *, VkPipeline, const shinfo *, int);
extern void feo_vk_bind_push(rs_t *, VkPipeline, const shinfo *, int);
extern int feo_vk_bind_args(rs_t *, VkPipeline, const shinfo *, int);
#define ab_encode feo_vk_ab_encode
#define bind_res feo_vk_bind_res
#define bind_push feo_vk_bind_push
#define bind_args feo_vk_bind_args
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "static int ab_init(VkPipeline p, int st, id<MTLFunction> fn, const shinfo *si) {\n    if (!fn",
            "struct VkCommandPool_T {",
            INIT,
        ),
        (
            "static void put_buf(rs_t *s,",
            "static MTLScissorRect metal_scissor(",
            REPLAY,
        ),
    ] {
        let from = text
            .find(start)
            .context("Missing Vulkan binding functions")?;
        let to = from
            + text[from..]
                .find(end)
                .context("Missing Vulkan binding end")?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
