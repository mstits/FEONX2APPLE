//! The host owns the Metal conversion pipeline and submission. Rust scans
//! the replay stream, packs fan jobs and resolves query staging ranges.
use anyhow::{Context, Result};

const FAN_ABI: &str = r#"_Static_assert(sizeof(fan_job) == 56 && offsetof(fan_job, p) == 24 && sizeof(fan_p) == 32 &&
    offsetof(rs_t, cmd_end) == 40 && offsetof(rs_t, fj) == 56 && offsetof(rs_t, fan_from) == 80 &&
    offsetof(rs_t, pipe) == 96 && offsetof(rs_t, ib) == 1768 && offsetof(rs_t, isz) == 1792 &&
    offsetof(rs_t, dyn_fan) == 4744 && offsetof(rs_t, have_prim) == 4840 &&
    offsetof(struct VkPipeline_T, fan) == 400 && offsetof(struct VkPipeline_T, eds) == 556 &&
    offsetof(struct VkBuffer_T, off) == 24 && sizeof(c_drawind) == 32 &&
    sizeof(c_draw) == sizeof(VkDrawIndirectCommand) && sizeof(c_drawi) == sizeof(VkDrawIndexedIndirectCommand) &&
    VK_PRIMITIVE_TOPOLOGY_TRIANGLE_FAN == 5 && EDS_PRIM == 4, "Vulkan fan ABI");
extern uint64_t feo_vk_fan_capacity(uint64_t, uint32_t, uint64_t);
extern void feo_vk_fan_indices(uint32_t *, uint64_t);
extern uint64_t feo_vk_fan_scan(rs_t *, const chdr *, uint32_t);
extern uint64_t feo_vk_fan_lookup(rs_t *, const c_drawi *);
extern void feo_vk_fan_indirect(rs_t *, const c_drawind *, const uint8_t *, size_t);
"#;

const FAN: &str = r#"static void fan_prepare(rs_t *s, const chdr *h) {
    s->fan_out = nil;
    uint64_t size = feo_vk_fan_scan(s, h, g_fan_pipes);
    s->fan_out = fan_convert(s->cb, s->fj, s->nfj, size);
    if (!s->fan_out) s->nfj = 0;
}
int feo_vk_fan_retry(rs_t *s) {
    end_rp(s, 0); s->cut = 1;
    return pre_draw(s);
}
static void fan_indexed(rs_t *s, const c_drawi *x) {
    uint64_t at = feo_vk_fan_lookup(s, x);
    if (at != UINT64_MAX) fan_draw_converted(s, s->fan_out, at);
}
void feo_vk_fan_arrays(rs_t *s, const c_draw *x) {
    fan_arrays(s, x);
    g_n_draw++;
}
void feo_vk_fan_batch(rs_t *s, const fan_job *jobs, uint32_t n, uint64_t size) {
    id<MTLBuffer> out = fan_convert(s->cb, jobs, n, size);
    if (out && pre_draw(s)) {
        for (uint32_t i = 0; i < n; i++) fan_draw_converted(s, out, jobs[i].at);
        g_n_draw += n;
    }
}
static void fan_indirect(rs_t *s, const c_drawind *x) {
    split_submit(s); // GPU writes to the argument buffer must have completed.
    id<MTLBuffer> b = mem_buf(x->b->mem);
    if (x->indexed || pre_draw(s)) feo_vk_fan_indirect(s, x, b.contents, b.length);
}
"#;

const COPY: &str = r#"typedef struct { uint64_t pending; uint32_t count, elem; } query_plan;
extern query_plan feo_vk_query_plan(const c_qcopy *);
extern void feo_vk_query_write(rs_t *, const c_qcopy *, query_plan, uint64_t, uint8_t *, void *, void *);
void feo_vk_query_blit(rs_t *s, void *src, uint64_t start, void *dst, uint64_t off, size_t len) {
    [blit(s, C_QCOPY) copyFromBuffer:(__bridge id<MTLBuffer>)src sourceOffset:start
        toBuffer:(__bridge id<MTLBuffer>)dst destinationOffset:off size:len];
}
static void copy_queries(rs_t *s, const c_qcopy *x) {
    if (!x->dst->mem) { RED1("query results copied into a buffer without bound memory"); return; }
    query_plan plan = feo_vk_query_plan(x);
    if (!plan.count) return;
    if (plan.pending == s->sq->v) split_submit(s);
    else if (plan.pending && (x->fl & VK_QUERY_RESULT_WAIT_BIT)) wait_done(plan.pending);
    uint64_t done = atomic_load(&g_done);
    id<MTLBuffer> stage = [g_dev newBufferWithLength:(size_t)plan.count * plan.elem options:MTLResourceStorageModeShared];
    if (!stage) { RED1("cannot allocate staging for query copies"); return; }
    id<MTLBuffer> dst = mem_buf(x->dst->mem);
    feo_vk_query_write(s, x, plan, done, stage.contents, (__bridge void *)stage, (__bridge void *)dst);
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (first, after, replacement) in [
        (
            "static int fan_scan_passes(",
            "static id<MTLComputePipelineState> g_fan_ps;",
            "",
        ),
        (
            "static id<MTLBuffer> g_fan_ib;",
            "static id<MTLBuffer> g_fan_ib;",
            FAN_ABI,
        ),
        (
            "        uint64_t n = g_fan_tris",
            "        id<MTLBuffer> b =",
            "        uint64_t n = feo_vk_fan_capacity(g_fan_tris, tris, g_dev.maxBufferLength);\n",
        ),
        (
            "        uint32_t *ix = b.contents;",
            "        g_fan_ib = b;",
            "        feo_vk_fan_indices(b.contents, n);\n",
        ),
        (
            "// Converts the indexed fans",
            "extern void feo_vk_write_query_result(",
            FAN,
        ),
        (
            "static void copy_queries(",
            "static uint32_t mip_dim(",
            COPY,
        ),
    ] {
        let start = text
            .find(first)
            .with_context(|| format!("Missing fan replay marker {first}"))?;
        let end = start
            + text[start..]
                .find(after)
                .with_context(|| format!("Missing fan replay boundary {after}"))?;
        text.replace_range(start..end, replacement);
    }
    Ok(())
}
