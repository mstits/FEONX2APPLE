// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The Metal replay loop consumes 8-byte aligned command records. Check its
//! flexible array offsets separately, as sizeof(c_brp) includes tail padding.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"
_Static_assert(C_BRP == 1 && C_BREND == 2 && C_ERP == 3 && C_PIPE == 4 && C_SETS == 5 &&
    C_VB == 6 && C_IB == 7 && C_VP == 8 && C_SC == 9 && C_VPC == 35 && C_SCC == 36 &&
    C_EDS == 37 && MAX_VIEWPORTS == 16, "Vulkan command ABI");
_Static_assert(sizeof(struct VkCommandBuffer_T) == 320 && __builtin_offsetof(struct VkCommandBuffer_T, sets) == 64 &&
    sizeof(push_set) == 56 && sizeof(struct VkRenderPass_T) == 396 && sizeof(struct VkFramebuffer_T) == 144,
    "Vulkan record handles");
_Static_assert(sizeof(chdr) == 8 && sizeof(c_brp) == 40 && __builtin_offsetof(c_brp, clear) == 36 &&
    sizeof(c_brend) == 520 && __builtin_offsetof(c_brend, col) == 40 && sizeof(c_pipe) == 16 &&
    sizeof(c_sets) == 144 && __builtin_offsetof(c_sets, dyn) == 144 && sizeof(c_vb) == 352 &&
    sizeof(c_ib) == 24 && sizeof(c_vp) == 8 && sizeof(c_sc) == 8 && sizeof(c_eds) == 24,
    "Vulkan record layouts");
_Static_assert(sizeof(VkRenderingInfo) == 72 && sizeof(VkRenderingAttachmentInfo) == 72 &&
    sizeof(VkRenderPassBeginInfo) == 64 && sizeof(VkCommandBufferAllocateInfo) == 32 &&
    sizeof(VkWriteDescriptorSet) == 64, "Vulkan record inputs");

void *feo_vk_record_alloc(size_t n) { return zalloc(n); }
_Noreturn void feo_vk_record_oom(size_t n) { die("[vk] out of command buffer memory %zu", n); }
void feo_vk_record_fan(void) { g_fan_pipes++; }
void feo_vk_record_snapshot(desc_t *out, const desc_t *prev, uint32_t n) {
    // Assignment retains Metal objects inside the per-push descriptor copy.
    for (uint32_t i = 0; i < n; ++i) out[i] = prev[i];
}

void feo_vk_record_diagnostic(uint32_t kind, uint32_t a, uint32_t b) {
    switch (kind) {
    case 0: LOG("[vk] [RED] render pass: %u attachments, %u subpasses", a, b); break;
    case 1: RED1("render pass has %u subpasses: only the first is used", a); break;
    case 2: RED1("input attachments not implemented"); break;
    case 3: LOG("[vk] [RED] framebuffer with %u attachments", a); break;
    case 4: RED1("vkCmdBeginRendering multiview (viewMask %#x) not implemented", a); break;
    case 5: RED1("vkCmdBeginRendering with %u color attachments (limit 8)", a); break;
    case 6: RED1("pipeline bind point %d not implemented", (int)a); break;
    case 7: RED1("push descriptor: set %u has no push descriptor layout", a); break;
    }
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, after, expected, prefix) in [
        (
            "VK(vkCreateRenderPass,",
            "// ---------- Shaders and pipelines",
            4,
            "",
        ),
        (
            "static void *rec(VkCommandBuffer",
            "// Vulkan 1.3 / 1.4 core names",
            32,
            BRIDGE,
        ),
    ] {
        let from = text.find(start).context("Missing Vulkan record start")?;
        let to = text.find(after).context("Missing Vulkan record end")?;
        let mut declarations = String::from(prefix);
        let mut count = 0;
        for line in text.get(from..to).context("Vulkan record section")?.lines() {
            if let Some(rest) = line.strip_prefix("VK(") {
                let (signature, _) = rest.split_once(" {").context("Vulkan record signature")?;
                declarations.push_str("VK_RUST(");
                declarations.push_str(signature);
                declarations.push_str(";\n");
                count += 1;
            }
        }
        ensure!(
            count == expected,
            "Unexpected Vulkan record exports at {start}"
        );
        text.replace_range(from..to, &declarations);
    }
    Ok(())
}
