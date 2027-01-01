// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Layered passes share the replay-owned texture registry, attachment state
//! and existing pipeline resolver. Keep ARC references on the submit thread.
use super::splice;
use anyhow::Result;

const GROUP: &str = r#"        extern int feo_m6_groupable(const nvn_rbind *, int);
        if (!feo_m6_groupable(sh->rf.b, sh->rf.nb)) return 0;
"#;

const LAYERS: &str = r#"static void sm_plan(NvProg *);
typedef struct { NSUInteger width, height, layers; uint32_t format, kind; } feo_m6_image_info;
_Static_assert(sizeof(feo_m6_image_info) == 32 && MTLTextureType2DArray == 3 && MTLTextureType3D == 7 &&
    sizeof(g_sm_plan) == 12 && sizeof(R.clear_c) == 8 && sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, rw) == 1,
    "layered target ABI");
feo_m6_image_info feo_m6_image(const tex_t *tex, int face) {
    id<MTLTexture> t = tex_mtl_replay(tex);
    if (!t || t.sampleCount != 1 || mtl_fmt_block(t.pixelFormat) || mtl_fmt_depth(t.pixelFormat) || (face && pf_int_kind(t.pixelFormat))) return (feo_m6_image_info){0};
    MTLTextureType k = t.textureType;
    if (k != MTLTextureType2DArray && k != MTLTextureTypeCube && k != MTLTextureTypeCubeArray &&
        (face || k != MTLTextureType3D || !sm_mrt_on())) return (feo_m6_image_info){0};
    return (feo_m6_image_info){t.width, t.height, k == MTLTextureType3D ? t.depth : t.arrayLength, (uint32_t)t.pixelFormat, (uint32_t)k};
}
int feo_m6_reads(NvProg *pr) { return draw_samples_rt(pr); }
const uint8_t *feo_m6_regroup(const uint8_t *p, NvProg *pr) { return rg_plan(p, pr); }
int feo_m6_amplify(NvProg *pr, const uint32_t *formats) {
    typeof(g_pass) keep = g_pass;
    memcpy(g_pass.cfmt, formats, sizeof g_pass.cfmt);
    g_pass.dfmt = g_pass.sfmt = 0; g_pass.samples = 1;
    g_pso_amp = 1; id ps = pso_get(pr, nil); g_pso_amp = 0; g_pass = keep;
    if (!ps) g_sm_nwait++;
    return ps != nil;
}
extern const char *feo_m6_layers(NvProg *, const p_set_rt *, const uint8_t *, const uint8_t **, void *, const uint8_t *, int);
static void sm_plan(NvProg *pr) {
    g_sm_plan.on = 0;
    if (!pr || !pr->sh[0] || pr->sh[0]->layer_out) return;
    const char *why = feo_m6_layers(pr, &R.rt, g_exec_next, &g_rg_redirect, &g_sm_plan, R.clear_c, R.clear_d || R.clear_s);
    if (why && *why) { PD("M %llu no slice merge: %s", g_stat_pass + 1, why); }
    else if (why && R.rt.color[0] && R.rt.has_cview[0]) {
        const view_t *v = &R.rt.cview[0];
        PD("M %llu no slice merge: targets (n %d, view levels %d layers %d fmt %d target %d=%d, min_layer %d)", g_stat_pass + 1, sm_nc(&R.rt), v->set_levels, v->set_layers, v->set_format, v->set_target, v->target, v->min_layer);
    }
}
"#;

const FACES: &str = r#"typedef struct { const nvn_rbind *bindings[2]; int counts[2]; uint32_t channels, outputs; int restart; } feo_m6_fragment;
const struct { void *pipelines, *previous; pso_key *key; int *count; uint64_t *waits; }
    feo_m6_faces = {g_fsp_ps, g_fsp_last_ps, &g_fsp_last_key, &g_fsp_last_n, &g_fsp_nwait};
_Static_assert(sizeof(feo_m6_fragment) == 40 && sizeof(feo_m6_faces) == 40 && sizeof(pso_key) == 424 && sizeof(g_fsp_plan) == 12, "face pipeline ABI");
int feo_m6_maps(void) {
    pso4_init(); if (!g_comp4) return 0;
    if (!g_fsp_map[0]) for (int i = 0; i < 8; i++) {
        g_fsp_map[i] = [MTLLogicalToPhysicalColorAttachmentMap new];
        [g_fsp_map[i] setPhysicalIndex:0 forLogicalIndex:(NSUInteger)i];
    }
    return 1;
}
int feo_m6_face_key(NvProg *pr, uint32_t format, int face, pso_key *k) {
    uint32_t cf[8] = {0}; cf[face] = format;
    pso_key_fill(k, pr->sh[0], pr->sh[1], cf, 0, 0, 1, 0);
    if (k->logic || k->atest) return 0;
    k->fsfn = FSP_MARK; k->sb_checked = sb_fits_elig3(NULL, pr->sh[0], pr->sh[1]) ? 255 : 0;
    return 1;
}
void *feo_m6_face_pipeline(NvProg *pr, pso_key *k) { return (__bridge void *)sm_amp_get(k, pr->sh[0], pr->sh[1]); }
extern void feo_m6_faces_plan(NvProg *, const p_set_rt *, const feo_m6_fragment *, const p_draw *, const p_draw_idx *, void *);
static void fsp_plan(NvProg *pr, const p_draw *dw, const p_draw_idx *di) {
    g_fsp_plan.on = 0;
    static int mode = -1; if (mode < 0) { mode = sw_mode("DM_NVN_FACE_SPLIT", 1); if (!mode) MLOG("DM_NVN_FACE_SPLIT=0: a draw into several layers of one texture level keeps a target per layer"); }
    if (!sw_on(mode) || !pr || !pr->sh[0] || !pr->sh[1] || pr->sh[2] || pr->sh[3] || pr->sh[4] || pr->sh[0]->layer_out || !R.has_rt) return;
    if (S.rast_discard || S.tf_on || S.ms.a2c || S.color.blend_en || R.clear_d || R.clear_s || g_pso_lmap || memcmp(R.clear_c, (uint8_t[8]){0}, 8)) return;
    __unsafe_unretained NvShader *vs = pr->sh[0], *fs = pr->sh[1];
    if (!fs->rf.color_known || fs->rf.may_discard || fs->rf.writes_smask) return;
    feo_m6_fragment state = {{vs->rf.b, fs->rf.b}, {vs->rf.nb, fs->rf.nb}, S.chmask.mask, fs->rf.color_mask, S.restart.on};
    feo_m6_faces_plan(pr, &R.rt, &state, dw, di, &g_fsp_plan);
}
"#;

pub fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "        for (int i = 0; i < sh->rf.nb; i++) { const nvn_rbind *b = &sh->rf.b[i];\n            if (b->rw) return 0;",
        "    }\n    return 1;\n}\n_Static_assert(OP_JUMP ==",
        GROUP,
    )?;
    splice(
        src,
        "static void sm_plan(NvProg *pr) {",
        "// Face-split draws (DM_NVN_FACE_SPLIT, on by default",
        LAYERS,
    )?;
    splice(
        src,
        "static void fsp_plan(NvProg *pr, const p_draw *dw, const p_draw_idx *di) {",
        "// Experimental RT range candidate:",
        FACES,
    )
}
