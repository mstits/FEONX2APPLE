// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the Metal references and the teardown registry in the pinned host.
//! The clock and display hooks also remain replaceable by host test doubles.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"
#define SWAP_OFFSET(t, f, n) _Static_assert(__builtin_offsetof(t, f) == (n), #t "." #f " ABI")
_Static_assert(sizeof(struct VkSwapchainKHR_T) == 192 && sizeof(pthread_mutex_t) == 64 &&
    sizeof(pthread_cond_t) == 48 && sizeof(struct timespec) == 16, "Vulkan swapchain ABI");
SWAP_OFFSET(struct VkSwapchainKHR_T, img, 8);
SWAP_OFFSET(struct VkSwapchainKHR_T, ticket, 40);
SWAP_OFFSET(struct VkSwapchainKHR_T, held, 72);
SWAP_OFFSET(struct VkSwapchainKHR_T, mu, 80);
SWAP_OFFSET(struct VkSwapchainKHR_T, cv, 144);
_Static_assert(sizeof(struct VkImage_T) == 104 && VK_IMAGE_TYPE_2D == 1 &&
    sizeof(struct VkFence_T) == 8, "Vulkan image and fence ABI");
SWAP_OFFSET(struct VkFence_T, val, 0);
SWAP_OFFSET(struct VkImage_T, f, 8);
SWAP_OFFSET(struct VkImage_T, w, 24);
SWAP_OFFSET(struct VkImage_T, serial, 56);
SWAP_OFFSET(struct VkImage_T, usage, 64);
SWAP_OFFSET(struct VkImage_T, swap, 100);
SWAP_OFFSET(VkSwapchainCreateInfoKHR, minImageCount, 32);
SWAP_OFFSET(VkSwapchainCreateInfoKHR, imageFormat, 36);
SWAP_OFFSET(VkSwapchainCreateInfoKHR, imageExtent, 44);
SWAP_OFFSET(VkSwapchainCreateInfoKHR, imageUsage, 56);
SWAP_OFFSET(VkPresentInfoKHR, swapchainCount, 32);
SWAP_OFFSET(VkPresentInfoKHR, pSwapchains, 40);
SWAP_OFFSET(VkPresentInfoKHR, pImageIndices, 48);
SWAP_OFFSET(VkPresentInfoKHR, pResults, 56);
#undef SWAP_OFFSET

const fmt_t *feo_vk_swap_format(VkFormat format) {
    dev_init();
    const fmt_t *f = feo_vk_fmt_of(format);
    if (f && f->pf != MTLPixelFormatInvalid) return f;
    LOG("[vk] [RED] swap chain format %d not mapped", format);
    return NULL;
}
void *feo_vk_swap_alloc(size_t size) { return zalloc(size); }
void feo_vk_swap_textures(VkSwapchainKHR sc, const VkSwapchainCreateInfoKHR *ci) {
    @autoreleasepool {
        for (uint32_t i = 0; i < sc->n; i++) {
            VkImage im = sc->img[i];
            MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:im->f->pf width:im->w height:im->h mipmapped:NO];
            td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead | (im->usage & VK_IMAGE_USAGE_STORAGE_BIT ? MTLTextureUsageShaderWrite : 0);
            td.storageMode = MTLStorageModePrivate;
            im->tex = [g_dev newTextureWithDescriptor:td];
            im->serial = mtl_ext_tex((__bridge void *)im->tex);
        }
    }
    vk_live_add(sc, dtor_swap);
    VLOG("swap chain %ux%u format %d, %u images (at least %u requested), present mode %d", ci->imageExtent.width, ci->imageExtent.height, ci->imageFormat, sc->n, ci->minImageCount, ci->presentMode);
}
int feo_vk_swap_untrack(VkSwapchainKHR sc) { return vk_live_del(sc); }
void feo_vk_swap_destroy(VkSwapchainKHR sc) { dtor_swap(sc); }

_Atomic uint64_t *feo_vk_swap_next(void) { return &g_next_acq; }
uint64_t feo_vk_swap_now(void) { return g_vk_now_ns(); }
int feo_vk_swap_ready(uint64_t tk) { return g_vk_ticket_ready(tk); }
int feo_vk_swap_wait(uint64_t tk, uint64_t ns) { return g_vk_ticket_wait(tk, ns); }
void feo_vk_swap_sleep(uint64_t ns) { g_vk_sleep_ns(ns); }
int feo_vk_swap_active(void) { return g_vk_link_active(); }
int feo_vk_swap_silent(void) { return g_vk_link_silent(); }
int feo_vk_swap_tick(int vsyncs, uint64_t ns) { return g_vk_link_wait_tick(vsyncs, ns); }
uint64_t feo_vk_swap_value(void) {
    pthread_mutex_lock(&g_qmu); uint64_t v = g_ev_val; pthread_mutex_unlock(&g_qmu);
    return v;
}
void *feo_vk_swap_event(void) { return (__bridge void *)g_ev; }

"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let index = |marker: &str| {
        text.find(marker)
            .with_context(|| format!("Missing Vulkan swapchain marker {marker}"))
    };
    let start = index("VKB(vkCreateSwapchainKHR,")?;
    let clock = index("static uint64_t g_next_acq;")?;
    let pacing = index("static uint64_t vk_rem_ns(")?;
    let frames = index("static uint64_t g_frames;")?;
    let present = index("VKB(vkQueuePresentKHR,")?;
    let end = index("// ---------- Function lookup")?;
    let mut bridge = text[clock..pacing].replace(
        "static uint64_t g_next_acq;",
        "static _Atomic uint64_t g_next_acq;",
    );
    bridge.push_str(BRIDGE);
    bridge.push_str(
        &text[frames..present].replace("static void frame_end(", "void feo_vk_swap_frame_end("),
    );
    let mut count = 0;
    for line in text[start..end].lines() {
        let signature = if let Some(rest) = line.strip_prefix("VKB(") {
            bridge.push_str("VKB_RUST(");
            rest
        } else if let Some(rest) = line.strip_prefix("VK(") {
            bridge.push_str("VK_RUST(");
            rest
        } else {
            continue;
        };
        let (args, _) = signature
            .split_once(" {")
            .context("Vulkan swapchain signature")?;
        bridge.push_str(args);
        bridge.push_str(";\n");
        count += 1;
    }
    ensure!(count == 5, "Expected five Vulkan swapchain exports");
    bridge.push('\n');
    text.replace_range(start..end, &bridge);
    Ok(())
}
