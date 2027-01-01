// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep capture URLs and error strings under ARC. The queue worker owns
//! phase transitions, clock selection and trigger state in Rust.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static int ts_mode(void) {",
        "static int seg_ts(void)",
        r#"extern int feo_m1_ts_mode(void);
static int ts_mode(void) { return feo_m1_ts_mode(); }
"#,
    )?;
    splice(
        src,
        "// ---------- Same-process alternating measurement",
        "static NSString *gpu_capture_dir(void) {",
        r#"static int g_ub_n = -1;
extern int feo_m1_alternate(uint64_t), ub_skip(const char *);
extern void mtl_ub_present(double), feo_m1_capture_frame(uint64_t);
int *feo_m1_var(const char *name) {
    return !strcmp(name, "g_dm_present_link") ? &g_dm_present_link : dlsym(RTLD_DEFAULT, name);
}
static long ab_len(void); static void ab_frame(uint64_t f);
"#,
    )?;
    splice(
        src,
        "static void gpu_capture_frame(uint64_t f) {",
        "        time_t now = time(NULL); struct tm tm;",
        r#"void feo_m1_capture_end(void) { [MTLCaptureManager.sharedCaptureManager stopCapture]; }
int feo_m1_capture_begin(uint64_t f, uint64_t count) {
    MTLCaptureManager *m = MTLCaptureManager.sharedCaptureManager;
    if (![m supportsDestination:MTLCaptureDestinationGPUTraceDocument]) {
        MLOG("[RED] DM_GPU_CAPTURE: this build cannot write GPU traces (iOS: MetalCaptureEnabled, a build made with DM_METAL_CAPTURE=1; Mac: MTL_CAPTURE_ENABLED=1)");
        return 0;
    }
    NSString *dir = gpu_capture_dir();
    if (!dir) return 0;
    gpu_capture_prune(dir);
    {
"#,
    )?;
    splice(
        src,
        "        if ([m startCaptureWithDescriptor:d error:&err]) { g_cap_on",
        "// GPU timing registration:",
        r#"        if (![m startCaptureWithDescriptor:d error:&err]) {
            MLOG("[RED] DM_GPU_CAPTURE: the capture did not start: %s", err.localizedDescription.UTF8String);
            return 0;
        }
        MLOG("DM_GPU_CAPTURE: capturing frames %llu to %llu into %s", f, f + count - 1, path.UTF8String);
        return 1;
    }
}
void mtl_set_frame(uint64_t f) {
    atomic_store(&g_cur_frame, f);
    if (g_ub_n) g_ub_n = feo_m1_alternate(f);
    if (ab_len()) ab_frame(f);
    feo_m1_capture_frame(f);
}
"#,
    )?;
    splice(
        src,
        "static int fast_wake(void) {",
        "int feo_m1_wait_event(uint64_t fence, uint64_t ms) {",
        r#"extern int feo_m1_fast_wake(void);
static int fast_wake(void) { return feo_m1_fast_wake(); }
"#,
    )
}
