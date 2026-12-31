// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep registration and PFN checks in the pinned Vulkan translation unit.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"
_Static_assert(C_DRAWI == 10 && C_COPYB == 11 && C_COPYB2I == 12 && C_DRAW == 13 && C_PUSH == 14 &&
    C_COPYI == 15 && C_COPYI2B == 16 && C_QRESET == 17 && C_QTS == 18 && C_QBEGIN == 19 && C_QEND == 20 &&
    C_CLEARI == 21 && C_STENCIL == 22 && C_DISPATCH == 23 && C_DYN == 24 && C_DRAWIND == 25 &&
    C_FILL == 26 && C_UPDATE == 27 && C_RESOLVE == 28 && C_BLIT == 29 && C_EV == 30 &&
    C_EXEC == 31 && C_QCOPY == 32 && C_CLEARA == 33 && C_BARRIER == 34, "Vulkan command opcodes");
_Static_assert(__builtin_offsetof(struct VkBuffer_T, usage) == 8 &&
    __builtin_offsetof(struct VkQueryPool_T, n) == 4 && sizeof(struct VkEvent_T) == 8 &&
    __builtin_offsetof(struct VkImage_T, fmt) == 16 && __builtin_offsetof(struct VkImage_T, samples) == 44 &&
    __builtin_offsetof(struct VkImage_T, usage) == 64, "Vulkan recording handle ABI");
_Static_assert(sizeof(c_update) == 24 && __builtin_offsetof(c_update, data) == 20 &&
    sizeof(c_copyi) == 24 && __builtin_offsetof(c_copyi, r) == 20 &&
    sizeof(c_resolve) == 24 && __builtin_offsetof(c_resolve, r) == 20 &&
    __builtin_offsetof(c_exec, cb) == 8 && __builtin_offsetof(c_cleari, r) == 32 &&
    __builtin_offsetof(c_blit, r) == 24 && __builtin_offsetof(c_copyb, r) == 24 &&
    __builtin_offsetof(c_copyb2i, r) == 24 && __builtin_offsetof(c_copyi2b, r) == 24,
    "Vulkan variable-length command ABI");
_Static_assert(sizeof(VkImageCopy) == 68 && sizeof(VkImageResolve) == 68 &&
    sizeof(VkBufferCopy) == 24 && sizeof(VkBufferImageCopy) == 56 && sizeof(VkImageBlit) == 80 &&
    sizeof(VkImageCopy2) == 88 && sizeof(VkImageResolve2) == 88 &&
    sizeof(VkBufferCopy2) == 40 && sizeof(VkBufferImageCopy2) == 72 && sizeof(VkImageBlit2) == 96,
    "Vulkan transfer region ABI");

uint64_t feo_vk_cmd_done(void) { return atomic_load(&g_done); }
void feo_vk_cmd_forget_sets(VkCommandBuffer cb) { memset(cb->sets, 0, sizeof cb->sets); }

void feo_vk_cmd_diagnostic(uint32_t kind, uint32_t a, uint32_t b, uint32_t c) {
    switch (kind) {
    case 0: RED1("dispatch with a base workgroup (%u, %u, %u) not implemented", a, b, c); break;
    case 1: RED1("device mask %#x: there is one device", a); break;
    case 2: RED1("vkCmdUpdateBuffer destination usage, alignment or range"); break;
    case 3: RED1("vkCmdBlitImage usage, layout, sample count or filter"); break;
    case 4: RED1("vkCmdResolveImage usage, layout, format or sample count"); break;
    case 5: RED1("render passes with several subpasses not implemented: the next subpass draws into the first one's attachments"); break;
    case 6: RED1("query copy range, destination usage or alignment"); break;
    case 7: RED1("push constant out of range: offset %u length %u", a, b); break;
    }
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let start = text
        .find("VK(vkCmdDrawIndexed,")
        .context("Vulkan draw entry point")?;
    let end = text
        .find("// ---------- Command buffers: replay at submit")
        .context("Vulkan replay marker")?;
    let recording = text.get(start..end).context("Vulkan recording section")?;
    let mut declarations = String::from(BRIDGE);
    let mut count = 0;
    for entry in recording.split("VK(").skip(1) {
        let (signature, _) = entry
            .split_once(") {")
            .context("Vulkan recording signature")?;
        ensure!(
            signature.starts_with("vk") && !signature.contains('{'),
            "Unexpected Vulkan recording declaration"
        );
        declarations.push_str("VK_RUST(");
        declarations.push_str(signature);
        declarations.push_str(");\n");
        count += 1;
    }
    ensure!(
        count == 54,
        "Expected 54 Vulkan draw, transfer and event entry points"
    );
    text.replace_range(start..end, &declarations);
    Ok(())
}
