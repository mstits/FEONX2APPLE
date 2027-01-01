//! Share the existing renderer's storage with the Rust memory report and
//! reset routines. The owner, registry and residency locks stay distinct.
use super::splice;
use anyhow::Result;

const CENSUS: &str = r#"const struct {
    os_unfair_lock *owner, *registry, *residence;
    pthread_mutex_t *deferred_mu;
    int *count;
    void *registry_base, *deferred, *resident, *temporary;
} feo_more_census = {
    &g_smu, &g_rmu, &g_res_mu, &g_deferred_mu, &g_ntreg, &g_treg,
    &g_deferred, &g_res_objects, &g_tmp_res_objects
};
_Static_assert(sizeof(treg_t) == 600 && offsetof(treg_t, ok) == 0 && offsetof(treg_t, view) == 8 &&
    offsetof(treg_t, t.d.flags) == 100 && offsetof(treg_t, t.mem) == 176 && offsetof(treg_t, t.pool) == 184 &&
    offsetof(treg_t, palt) == 264 && offsetof(treg_t, alt) == 384 && offsetof(treg_t, im) == 416 &&
    offsetof(treg_t, retired) == 504 && offsetof(treg_t, gone) == 508 && offsetof(pool_t, magic) == 0 &&
    offsetof(pool_t, flags) == 4 && MAGIC('P','O','O','L') == 0x4c4f4f50, "Texture census layout");
"#;

const RESET: &str = r#"const struct {
    _Atomic uint64_t *resident;
    int *walk; void *attachments; int *count, *all;
    uint64_t *pass[11]; void *descriptor; uint64_t *previous[11], *seen_pass;
    uint32_t *seen; int *nseen;
    gp_slot *slots; int *slot, *last; void *labels; int *capacity, *n, *dropped, *state, *current;
    const void **encoder; long *first, *final, *every; uint64_t *frame, *skip;
    double *min_ms; uint64_t *quiet, *reported;
    void *staging, *dirty; int *ndirty, *flushing; uint64_t *lo, *hi;
    void *mirrors; int *nmirror;
    os_unfair_lock *function_mu; void *functions;
    os_unfair_lock *base_mu; nvn_hmap *trimmed;
    void *pending, *ids; int *id_cap; feo_dsr_ranges *ranges;
    int *no_native; _Atomic int *cap; int *pre_tool; void *output; _Atomic int *failed;
} feo_more_reset = {
    &g_res_alloc_bytes, &g_ipool_rw_walk, g_ad, &g_ad_n, &g_ad_all,
    {&g_ad_need, &g_ad_free, &g_ad_wr, &g_ad_imgw, &g_ad_over, &g_ad_skipped,
     &g_ad_sbufw, &g_ad_gmemw, &g_ad_bufatt, &g_ad_mid, &g_ad_mid_bl}, &g_ad_pd,
    {&g_ad_pn, &g_ad_pf, &g_ad_pw, &g_ad_pi, &g_ad_po, &g_ad_ps, &g_ad_psb, &g_ad_pgm,
     &g_ad_pba, &g_ad_pmi, &g_ad_pmb}, &g_ad_seen_pass, g_ad_seen, &g_ad_nseen,
    g_gp_slots, &g_gp_slot, &g_gp_last_slot, &g_gp_lab, &g_gp_lab_cap, &g_gp_n,
    &g_gp_dropped, &g_gp_state, &g_gp_cur, &g_gp_e, &g_gp_f0, &g_gp_f1, &g_gp_every,
    &g_gp_frame, &g_gp_skip_frame, &g_gp_min_ms, &g_gp_quiet, &g_gp_reported,
    &g_gsb_st, g_rtmd, &g_nrtmd, &g_rtmd_flushing, &g_rtmd_env_lo, &g_rtmd_env_hi,
    g_rtm, &g_nrtm, &g_fc_lock, &g_fc_map, &g_pbase_lock, &g_pbase_trimmed, g_pp,
    &g_img_decomp_ids, &g_img_decomp_cap, &g_dsr_ranges, &g_dlss_no_native_out_mv,
    &g_present_cap_fps, &g_pre_tool, &g_pre_out, &g_pre_warm_failed
};
_Static_assert(sizeof(g_ad) == 512 && sizeof(g_ad_seen) == 1024 && GP_SLOTS == 4 && GP_HEAPS == 8 &&
    sizeof(gp_slot) == 72 && offsetof(gp_slot, busy) == 68 && sizeof(g_rtmd) == 256*168 &&
    sizeof(g_rtm) == 8*152 && offsetof(rtmd_ent, tex) == 128 && offsetof(typeof(*g_rtm), tex) == 128 &&
    offsetof(feo_dsr_ranges, n) == 408 && offsetof(feo_dsr_ranges, sa) == 420, "Renderer reset layout");
_Static_assert(PSO_PEND_MAX == 384 && sizeof(*g_pp) == 496 && offsetof(typeof(*g_pp), ps) == 424 &&
    offsetof(typeof(*g_pp), d) == 432 && offsetof(typeof(*g_pp), used) == 440 && offsetof(typeof(*g_pp), archived) == 460 &&
    offsetof(typeof(*g_pp), off) == 464 && offsetof(typeof(*g_pp), gen) == 480 && offsetof(typeof(*g_pp), order) == 488,
    "Pipeline reset layout");
extern void feo_more_present_reset(void);
static void mtl_bump_teardown(void) { feo_more_present_reset(); }
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int present_encode(id<MTLCommandBuffer>",
        "enum { PRESENT_FAILED,",
        "extern int present_crop_rect(id, const int *, NSUInteger *);\n",
    )?;
    for (start, end) in [
        (
            "extern void grab_capture(id<MTLTexture>",
            "extern void feo_m8_shot(",
        ),
        (
            "extern void grab_present(id<MTLTexture>",
            "__attribute__((ns_returns_retained)) id feo_capture_cb",
        ),
        (
            "extern int feo_hdr_route(MTLPixelFormat",
            "// The present's pipelines,",
        ),
        (
            "extern id<MTLRenderPipelineState> present_pipeline(",
            "extern id<MTLTexture> present_raw_src(",
        ),
        (
            "extern int feo_m8_present(id,",
            "typedef struct { id<MTL4FXSpatialScaler> sc; id<MTLTexture> in, out;",
        ),
        (
            "static int present_encode_m4(id<MTL4CommandBuffer>",
            "_Static_assert(sizeof(fx_state) == 104",
        ),
    ] {
        splice(src, start, end, "")?;
    }
    splice(
        src,
        "void feo_m8_display_shot(id src,",
        "id feo_m8_display_read_cb(",
        "const struct { void *grab, *fx; } feo_more_display = {&g_grab_cb, &g_fx_present};\n",
    )?;
    splice(
        src,
        "int feo_capture_encode(id cb, id src,",
        "void feo_capture_finish(void) {",
        "",
    )?;
    splice(
        src,
        "typedef struct { uintptr_t mem; uint64_t bytes; uint32_t flags, format; uint8_t kind, sparse; } feo_m8_census_meta;",
        "int feo_m8_census_gmem(",
        CENSUS,
    )?;
    splice(
        src,
        "static void mtl_bump_teardown(void) {",
        "#include \"nvn_capture.inc\"",
        RESET,
    )
}
