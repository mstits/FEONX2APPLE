// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the autorelease pool, queue lock and Metal object lifetimes in
//! Objective-C. Rust borrows the submission until this scope returns.
use anyhow::{Context, Result, ensure};

const COMPLETION: &str = r#"
_Static_assert(sizeof(query_write) == 24 && __builtin_offsetof(query_write, kind) == 16 &&
    __builtin_offsetof(struct VkQueryPool_T, val) == 8 && QW_OCC == 0 && QW_START == 1 &&
    QW_TS == 2 && QW_TS_FALLBACK == 3 && sizeof(MTLCounterResultTimestamp) == 8 &&
    __builtin_offsetof(MTLCounterResultTimestamp, timestamp) == 0, "Vulkan query write ABI");
extern void feo_vk_submit_complete(const query_write *, uint32_t, const uint64_t *,
    const MTLCounterResultTimestamp *, size_t, uint32_t, uint64_t, uint64_t);
"#;

const QUEUE: &str = r#"
// Vulkan queue submission
_Static_assert(sizeof(VkSubmitInfo) == 72 && __builtin_offsetof(VkSubmitInfo, commandBufferCount) == 40 &&
    __builtin_offsetof(VkSubmitInfo, pCommandBuffers) == 48 &&
    sizeof(VkSubmitInfo2) == 64 && __builtin_offsetof(VkSubmitInfo2, commandBufferInfoCount) == 32 &&
    __builtin_offsetof(VkSubmitInfo2, pCommandBufferInfos) == 40 &&
    sizeof(VkCommandBufferSubmitInfo) == 32 && __builtin_offsetof(VkCommandBufferSubmitInfo, commandBuffer) == 16 &&
    sizeof(struct VkFence_T) == 8 && VK_ERROR_FEATURE_NOT_PRESENT == -8, "Vulkan submission ABI");
_Static_assert(__builtin_offsetof(struct VkCommandBuffer_T, buf) == 32 &&
    __builtin_offsetof(struct VkCommandBuffer_T, n) == 40 && sizeof(chdr) == 8 &&
    __builtin_offsetof(struct VkBuffer_T, mem) == 16 && __builtin_offsetof(struct VkBuffer_T, off) == 24 &&
    __builtin_offsetof(c_copyb, r) == 24 && __builtin_offsetof(c_update, data) == 20 &&
    __builtin_offsetof(c_exec, cb) == 8 && sizeof(c_fill) == 32 &&
    C_BRP == 1 && C_BREND == 2 && C_QBEGIN == 19 && C_EXEC == 31, "Vulkan fast transfer ABI");

extern int feo_vk_submit_plan(const void *, VkFence, uint64_t, uint64_t,
    _Atomic uint64_t *, uint32_t *, uint32_t *);
extern void feo_vk_submit_encode(const void *, id<MTLCommandBuffer> __strong *, subq_t *);

int feo_vk_submit_memory(VkDeviceMemory m, uint64_t *length, void **base) {
    id<MTLBuffer> mb = mem_buf(m);
    if (!mb) return 0;
    *length = mb.length;
    *base = mb.contents;
    return 1;
}
void feo_vk_submit_replay(id<MTLCommandBuffer> __strong *cb, subq_t *sq, VkCommandBuffer cmd) {
    rs_t s = {0}; s.cb = *cb; s.sq = sq;
    replay(&s, cmd);
    *cb = s.cb;
}
void feo_vk_submit_queue(const void *batch, VkFence f) {
    dm_gfx_enter();
    @autoreleasepool {
        conv_sync();
        pthread_mutex_lock(&g_qmu);
        uint32_t cap = 0, nts = 0;
        if (!feo_vk_submit_plan(batch, f, g_ev_val, atomic_load(&g_done), &g_n_copy, &cap, &nts)) {
            id<MTLCommandBuffer> cb = [g_q commandBuffer];
            subq_t *sq = zalloc(sizeof *sq); sq->v = g_ev_val + 1; sq->cap = cap;
"#;

const FINISH: &str = r#"            feo_vk_submit_encode(batch, &cb, sq);
            submit_segment(cb, sq, f, 1);
        }
        g_n_submit++;
        pthread_mutex_unlock(&g_qmu);
    }
    dm_gfx_leave();
}
void feo_vk_submit_sparse(void) { RED1("sparse binding not implemented"); }
VKB_RUST(vkQueueSubmit, VkResult, VkQueue, uint32_t, const VkSubmitInfo *, VkFence);
VKB_RUST(vkQueueSubmit2, VkResult, VkQueue, uint32_t, const VkSubmitInfo2 *, VkFence);
VK_RUST(vkQueueBindSparse, VkResult, VkQueue, uint32_t, const VkBindSparseInfo *, VkFence);
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let count = text
        .find("// Per command buffer, before it is replayed:")
        .context("Vulkan count_ops")?;
    let queue = text
        .find("// ---------- Queue, fences, semaphores")
        .context("Vulkan queue section")?;
    ensure!(
        count < queue && text[count..queue].contains("static void count_ops("),
        "Unexpected Vulkan count_ops"
    );
    text.replace_range(count..queue, COMPLETION);

    let writes = text
        .find("        for (uint32_t i = 0; i < q->nwrites; i++) {")
        .context("Vulkan completion writes")?;
    let release = text
        .find("        if (last) { q->vis = nil;")
        .context("Vulkan submission cleanup")?;
    ensure!(writes < release, "Unexpected query completion order");
    text.replace_range(writes..release, "        feo_vk_submit_complete(q->writes, q->nwrites, visibility, tsr, tsn, ts_from, at, MTLCounterErrorValue);\n");

    let start = text
        .find("// Empty submissions and small buffer-only transfers")
        .context("Vulkan host transfers")?;
    let visibility = text
        .find("                sq->vis = [g_dev newBufferWithLength:")
        .context("Vulkan visibility buffer")?;
    let replay = text
        .find("                    rs_t s = {0}; s.cb = cb; s.sq = sq;")
        .context("Vulkan submit replay")?;
    let end = text
        .find("static void wait_done(uint64_t v) {")
        .context("Vulkan submission end")?;
    ensure!(
        start < visibility && visibility < replay && replay < end,
        "Unexpected Vulkan queue order"
    );
    let (setup, _) = text[visibility..replay]
        .split_once("            for (uint32_t i = 0; i < n; i++)")
        .context("Vulkan replay loop")?;
    let replacement = [QUEUE, "            if (sq->cap) {\n", setup, FINISH].concat();
    text.replace_range(start..end, &replacement);
    Ok(())
}
