//! Install the NVN object and command handlers after nvn_state. Keep each
//! registration in its original location so the ARM32 bridge scanner and
//! the Mach-O section see identical names, signatures and registration order.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{fs, path::Path};

const IMPORTS: &str = r#"
extern void feo_nvn_reset_pools(void);
#define FEO_IMPORT_UNCHECKED(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    DM_REGISTER("swnvn", nvn_impl, e_##name, {#name, (void *)h_##name})
#define FEO_IMPORT_CHECKED(name, ret, ...) \
    FEO_IMPORT_UNCHECKED(name, ret, __VA_ARGS__); \
    static const NVNT_##name chk_##name __attribute__((unused)) = h_##name
"#;

const BEGIN: &str = r#"#pragma push_macro("NVN")
#pragma push_macro("NVN_NOPROTO")
#undef NVN
#undef NVN_NOPROTO
#define NVN FEO_IMPORT_CHECKED
#define NVN_NOPROTO FEO_IMPORT_UNCHECKED
"#;
const END: &str = r#"#pragma pop_macro("NVN_NOPROTO")
#pragma pop_macro("NVN")
"#;

// These are private to hle_nvn.c. Keep one owner for the submission lock,
// scheduler counter, sparse pool lifetime and command memory allocator.
const ACCESSORS: &str = r#"
int feo_nvn_logging(void) { return g_log; }
void feo_nvn_vpool_taken(const void *p) { vpool_taken(p); }
void *feo_nvn_submit_mutex(void) { return &g_sub_mu; }
void feo_nvn_lock_submit(int enter) {
    if (enter) dm_host_mutex_lock(&g_sub_mu); else pthread_mutex_unlock(&g_sub_mu);
}
void feo_nvn_host_work(int delta) { dm_host_work += delta; }
void *feo_nvn_device_lookup(const char *name) { return nvn_lookup(name); }
uint64_t feo_nvn_buffer_generation(void) { return atomic_load_explicit(&g_unaddr_gen, memory_order_relaxed); }
void feo_nvn_buffer_flush(const void *p, ptrdiff_t offset, size_t size) {
    h_nvnMemoryPoolFlushMappedRange(p, offset, size);
}
int feo_nvn_queue_window_interval(const win_t *window) { return window_interval(window); }
_Atomic uint64_t *feo_nvn_queue_interval_changes(void) { return &g_itv_changes; }
uint8_t *feo_nvn_commands_alloc(NVNcommandBuffer *c, uint32_t op, uint32_t size) {
    uint8_t *p = cmd_alloc(CB(c), size);
    put_hdr(p, op, size);
    return p + sizeof(op_hdr);
}
int feo_nvn_commands_origin(NVNcommandBuffer *c) { return ((dev_t_ *)CB(c)->dev)->origin; }
int feo_nvn_commands_compact(void) { return g_rec_compact; }
"#;

pub fn apply(tree: &Path) -> Result<()> {
    let nvn = tree.join("dm/gfx/nvn");
    let path = nvn.join("hle_nvn.c");
    let source = pinned(
        &path,
        "e7df625488531fcb0f851f28b2ea7883dfc0c94e3470a794d2f4e261be817c01",
    )?;
    let teardown = nvn.join("hle_nvn_teardown.inc");
    let mut cleanup = pinned(
        &teardown,
        "542f30af9a663b5681fbd7f1b50598fef0b1fb8a802f18c173bef14b95725ea9",
    )?;
    pinned(
        &tree.join("dm/host/dm.h"),
        "90efc845b4086ec77a07a6e8799882953a57f4e1dd3bffb3a9710047429d7ce0",
    )?;
    pinned(
        &tree.join("dm/host/game_profile.h"),
        "e8a9d7d96e71129c6966e269c65db467492185a6c9e7a1da5276fab7b4554f5d",
    )?;
    for (name, hash) in [
        (
            "include/nvn.h",
            "4a3bd6602959449cbe5449cd45adf300db77e19542c35cde276a07632ea6d6a3",
        ),
        (
            "nvn_obj.h",
            "3d284ca8cf516bf55c38adc81fe2491b5c0acd344df76472a76cad5d96356db9",
        ),
        (
            "nvn_protos.h",
            "35bae852916d1a2aa8845dc37b4ea13a18887c279402e9cfaa76450565b84c59",
        ),
        (
            "nvn_queue.h",
            "6cc580ec213a825e36543c6a7f789d5d0b1d0b731f000544ad971e0d71da39c4",
        ),
        (
            "nvn_tex.h",
            "6345a38478027fa9eb2ea0a6c29bf887a7c746fe67df1e7ed42b66c9c8880ccd",
        ),
        (
            "nvn_mtl.h",
            "508646fbf8c18bd42ed906ee13cc1694d7e7ab20717e5a604f7fc6c4e13a5e98",
        ),
        (
            "nvn_rec.h",
            "223ce42ab6f57d4c351b468c3151c1e1f262453b1ff8e9db41c31567d867d118",
        ),
        (
            "nvn_raytrace.h",
            "d7775219accedf35ba836bc99f48dde100cf8b204b2fba68c4f223cbdfe0839d",
        ),
        (
            "nvn_accel.h",
            "4301609b9ba62b4d13819076be7d8700643dfc04ca44e54cf6defdc3b86bc389",
        ),
        (
            "nvn_timestamp.h",
            "90cd7838f2597acb81d5d1a789280a6c95a566804cd5b7c2026de5fd7acfc89e",
        ),
    ] {
        pinned(&nvn.join(name), hash)?;
    }

    // A few prototypes span two lines. Only the signature is retained. Each
    // range also removes the helpers and state owned by its Rust counterpart.
    let signature = Regex::new(r"(?m)^((?:NVN|NVN_NOPROTO)\(nvn\w+,[^)]*\)) \{")?;
    let mut output = String::with_capacity(source.len());
    let mut remaining = source.as_str();
    let mut total = 0;
    for (first, after, count) in [
        (
            "NVN(nvnDeviceBuilderSetDefaults,",
            "__attribute__((weak)) int dm_sdk_major",
            6,
        ),
        ("static void nvn_api(", "static uint8_t *vpool_reserve(", 21),
        ("static void pool_mark_addressed(", "#define TX(t)", 36),
        ("NVN(nvnTextureGetFlags,", "static void read_texels(", 25),
        ("#define SB(b)", "static pthread_mutex_t g_pk_mu", 23),
        ("NVN(nvnEventBuilderSetDefaults,", "#define CB(c)", 34),
        (
            "NVN(nvnCommandBufferClearColor,",
            "static inline int slots_fit(",
            4,
        ),
        (
            "NVN(nvnCommandBufferSetViewports,",
            "NVN(nvnCommandBufferBindProgram,",
            3,
        ),
        (
            "static inline void rec_stencil(",
            "NVN(nvnCommandBufferDrawArrays,",
            4,
        ),
        (
            "NVN(nvnCommandBufferDispatchCompute,",
            "static p_copy_b2t *rec_copy(",
            7,
        ),
        (
            "NVN(nvnCommandBufferSetBlendColor,",
            "// ---------- State objects:",
            1,
        ),
        ("#define WB(b)", "static int window_active(", 6),
        (
            "NVN(nvnWindowInitialize,",
            "static _Atomic uint64_t g_itv_changes",
            2,
        ),
        ("static int itv_log(", "static void trow(", 3),
        ("#define BB(b)", "NVN(nvnProgramSetDebugLabel,", 24),
        (
            "NVN(nvnSamplerBuilderSetReductionFilter,",
            "// Color state: alpha test function,",
            28,
        ),
        (
            "NVN(nvnBufferBuilderGetSize,",
            "NVN_NOPROTO(nvnSetExternalDebuggerEnabledNVX,",
            22,
        ),
        (
            "NVN(nvnCommandBufferBindTransformFeedbackBuffer,",
            "// Command buffer memory usage:",
            26,
        ),
        (
            "NVN(nvnProgramBuilderSetDefaults,",
            "NVN(nvnProgramInitializeFromBuilder,",
            15,
        ),
        (
            "NVN_NOPROTO(nvnDeviceCalculateAccelerationStructureMemoryRequirements,",
            "NVN_NOPROTO(nvnCommandBufferBuildAccelerationStructures,",
            1,
        ),
        (
            "NVN_NOPROTO(nvnQueueBuilderSetPrimaryQueue,",
            "NVN_NOPROTO(nvnCommandBufferSetZCullZF32CompressionEnable,",
            1,
        ),
        (
            "NVN(nvnCommandBufferSetViewport,",
            "// ---------- NVN2's DirtyTileMap",
            5,
        ),
        (
            "NVN_NOPROTO(nvnCommandBufferSetComputeEnable,",
            "static void rec_downsample(",
            23,
        ),
    ] {
        let start = remaining
            .find(first)
            .with_context(|| format!("Missing NVN block {first}"))?;
        output.push_str(&remaining[..start]);
        if total == 0 {
            output.push_str(IMPORTS);
        }
        let block = &remaining[start..];
        let end = block
            .find(after)
            .with_context(|| format!("Missing NVN boundary {after}"))?;
        output.push_str(BEGIN);
        let mut found = 0;
        for capture in signature.captures_iter(&block[..end]) {
            output.push_str(&capture[1]);
            output.push_str(";\n");
            found += 1;
        }
        ensure!(
            found == count,
            "Expected {count} NVN declarations starting at {first}"
        );
        total += found;
        output.push_str(END);
        remaining = &block[end..];
    }
    ensure!(total == 320, "Incomplete NVN object bindings");
    output.push_str(remaining);
    output.push_str(ACCESSORS);

    // Both texture and buffer address queries mark virtual pools atomically.
    // Match those stores when MapVirtual decides whether to register a range.
    let field = "if (o->asked ||";
    let at = output
        .find(field)
        .context("Missing MapVirtual address check")?;
    output.replace_range(
        at..at + field.len(),
        "if (__atomic_load_n(&o->asked, __ATOMIC_RELAXED) ||",
    );

    // The old descriptor tables lived in this C unit. Drop both Rust vectors
    // and reset published bases at the same point in host teardown.
    let start = cleanup
        .find("    pthread_mutex_lock(&g_dpool_mu);")
        .context("Missing descriptor pool cleanup")?;
    let end = cleanup
        .find("    pthread_mutex_lock(&g_rt_mu);")
        .context("Missing cleanup boundary")?;
    cleanup.replace_range(start..end, "    feo_nvn_reset_pools();\n\n");
    fs::write(teardown, cleanup)?;
    Ok(fs::write(path, output)?)
}
