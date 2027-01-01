//! Share completion state with Metal's submission callbacks. The host keeps
//! its queue drain and teardown-aware wait routines for replay and suspend.
use anyhow::{Context, Result, ensure};

const WRITE_RESULT: &str = r#"extern void feo_vk_write_query_result(uint8_t *, uint64_t, int, VkQueryResultFlags);
static inline void write_query_result(uint8_t *out, uint64_t value, int available, VkQueryResultFlags flags) {
    feo_vk_write_query_result(out, value, available, flags);
}

"#;

const BRIDGE: &str = r#"_Static_assert(sizeof(struct VkFence_T) == 8 && FENCE_NONE == UINT64_MAX &&
    sizeof(struct VkSemaphore_T) == 4 && sizeof(struct VkQueryPool_T) == 24 &&
    __builtin_offsetof(struct VkQueryPool_T, val) == 8 && __builtin_offsetof(struct VkQueryPool_T, ticket) == 16 &&
    __builtin_offsetof(VkFenceCreateInfo, flags) == 16 && __builtin_offsetof(VkQueryPoolCreateInfo, queryType) == 20 &&
    __builtin_offsetof(VkQueryPoolCreateInfo, queryCount) == 24 && sizeof(struct timespec) == 16, "Vulkan sync ABI");
const struct { pthread_mutex_t *lock; _Atomic uint64_t *done; } feo_vk_completion = { &g_done_mu, &g_done };
void feo_vk_wait_done(uint64_t ticket) { wait_done(ticket); }
void feo_vk_timedwait(const struct timespec *delay) { pthread_cond_timedwait_relative_np(&g_done_cv, &g_done_mu, delay); }
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let start = text
        .find("static void write_query_result(")
        .context("Vulkan query result writer")?;
    let end = start
        + text[start..]
            .find("static void copy_queries(")
            .context("Vulkan query copy")?;
    text.replace_range(start..end, WRITE_RESULT);

    let start = text
        .find("static int fence_done(")
        .context("Vulkan fence status")?;
    let end = start
        + text[start..]
            .find('\n')
            .context("Vulkan fence status end")?;
    text.replace_range(start..=end, "");

    let start = text
        .find("VKB(vkQueueWaitIdle,")
        .context("Vulkan sync start")?;
    let end = start
        + text[start..]
            .find("// ---------- Swapchain and present")
            .context("Vulkan sync end")?;
    let mut bridge = String::from(BRIDGE);
    let (mut direct, mut stacked) = (0, 0);
    for line in text[start..end].lines() {
        let signature = if let Some(tail) = line.strip_prefix("VK(") {
            direct += 1;
            bridge.push_str("VK_RUST(");
            tail
        } else if let Some(tail) = line.strip_prefix("VKB(") {
            stacked += 1;
            bridge.push_str("VKB_RUST(");
            tail
        } else {
            continue;
        };
        let (args, _) = signature
            .split_once(" {")
            .context("Vulkan sync signature")?;
        bridge.push_str(args);
        bridge.push_str(";\n");
    }
    ensure!(
        (direct, stacked) == (8, 4),
        "Expected 12 Vulkan sync functions"
    );
    bridge.push('\n');
    text.replace_range(start..end, &bridge);
    Ok(())
}
