//! Reflect each linked program once to serve all three draw hazard checks.
use super::splice;
use anyhow::{Context, Result};
pub(super) fn apply(src: &mut String) -> Result<()> {
    let offset = src
        .find("uint16_t pso_c_flags; } @end")
        .context("NvProg cache")?;
    src.insert_str(offset + "uint16_t pso_c_flags;".len(), " int8_t feo_late;");
    splice(
        src,
        "// The open draw pass has a draw whose shaders write an image or a storage buffer.",
        "static int g_vbar_pass_m = -1;",
        r#"typedef struct { const nvn_rbind *bindings; int count; uint32_t readonly; } feo_draw_stage;
_Static_assert(sizeof(nvn_rbind) == 28 && __builtin_offsetof(nvn_rbind, reg) == 4 &&
    NVN_RB_SBUFP == 6 && NVN_RB_IMG == 4 && NVN_RB_SBUFU == 16 && NVN_RB_GMEM == 28 &&
    NVN_RB_IMGU == 30 && NVN_RB_SBUFQ == 33 && NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45 &&
    NVN_RB_SBLEN == 35 && sizeof(sd_att) == 64 && __builtin_offsetof(sd_att, wrote) == 34,
    "Unexpected draw hazard ABI");
extern unsigned feo_draw_effects(const feo_draw_stage *);
extern int feo_draw_barrier(int, int, int, int, int);
extern uint32_t feo_draw_written(sd_att *, int, uint32_t, uint32_t, int, int, int);
static __attribute__((noinline)) void feo_draw_analyze(NvProg *pr) {
    feo_draw_stage stages[6] = {0};
    for (int i = 0; i < 6; ++i) {
        __unsafe_unretained NvShader *sh = pr->sh[i];
        if (sh) stages[i] = (feo_draw_stage){sh->rf.b, sh->rf.nb, sh->sb_ro};
    }
    unsigned effects = feo_draw_effects(stages);
    pr->c_sw = (int8_t)((effects & 7) + 1);
    pr->c_iw = (int8_t)(1 + !!(effects & 7));
    pr->feo_late = (int8_t)(1 + !!(effects & 8));
}
static int prog_swrites(NvProg *pr) {
    if (!pr) return 0;
    if (!pr->c_sw) feo_draw_analyze(pr);
    return pr->c_sw - 1;
}
static void order_note(NvProg *pr) {
    if (!pr || g_rp.late_res) return;
    if (!pr->feo_late) feo_draw_analyze(pr);
    g_rp.late_res = pr->feo_late - 1;
}
"#,
    )?;
    splice(
        src,
        "static void order_draw(NvProg *pr, int merged) {",
        "static void swrite_note(NvProg *pr) {",
        r#"static void order_draw(NvProg *pr, int merged) {
    int action = g_enc ? feo_draw_barrier(prog_swrites(pr), g_rp.order, g_rp.late_res, merged, g_rp.vdraws) : 0;
    if (!action) return;
    static unsigned seen;
    unsigned bit = 1u << ((!!g_rp.order << 1) | (action < 0));
    int ordered = g_rp.order != 0;
    if (action > 0) {
        [g_enc barrierAfterEncoderStages:MTLStageVertex beforeEncoderStages:(action & 1 ? MTLStageVertex : 0) | (action & 2 ? MTLStageFragment : 0) visibilityOptions:resource_vis()];
        g_rp.order = 0; g_rp.vbar = 1; g_order_vbar++;
        if (action & 1) g_rp.vdraws = 0;
    }
    const char *why = ordered ? "a shader write after an ordering barrier" : "a vertex-stage write after draws of the pass";
    const char *what = action < 0 ? "split here" : "barrier from the vertex stage in the pass";
    if (!(seen & bit)) { seen |= bit; MLOG("%s: %s (first case pass %llu)", why, what, g_stat_pass); }
    PD("M %llu %s; %s", g_stat_pass, why, what);
    if (action < 0) rp_end();
}
"#,
    )?;
    splice(
        src,
        "    int image_write = pr && pr->c_iw ? pr->c_iw - 1 : 0;",
        "    if (R.has_rt && __builtin_expect(g_sd_dup_mask != 0, 0))",
        r#"    if (pr && !pr->c_iw) feo_draw_analyze(pr);
    int image_write = pr && pr->c_iw > 1;
"#,
    )?;
    splice(
        src,
        "    int st_w = has_d && stencil_draw_may_write();",
        "static inline __attribute__((always_inline)) void udc_note_draw(",
        r#"    g_sd_pend = feo_draw_written(g_sd, g_nsd, g_sd_pend, raster_mask, image_write,
        has_d && S.ds.dt && S.ds.dw, has_d && stencil_draw_may_write());
}
"#,
    )
}
