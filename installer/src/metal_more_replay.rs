// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Bridge the serialized draw encoder after pipeline selection.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    let begin = "void feo_draw_render(const p_draw *dw,";
    let start = src
        .find(begin)
        .ok_or_else(|| anyhow::anyhow!("missing render entry"))?;
    src.insert_str(start, DRIVER);
    let marker = "    if (ps != g_enc_pso) { enc_r_pso(en, ps); g_enc_pso = ps; }\n    if (g_rp.sm_pass && g_rp.sm_applied";
    splice(src, marker, "// Compute pipelines by shader", FINISH)
}

const DRIVER: &str = r#"static void feo_more_diagnostic(NvProg *pr, int event, int arg) {
    switch (event) {
    case 1: PD("Z %llu draw skipped: empty scissor (%d,%d %dx%d, target %lux%lu)", g_stat_pass, R.sc.x, R.sc.y, R.sc.w, R.sc.h, (unsigned long)(g_rp_aw ?: g_pass.tw), (unsigned long)(g_rp_ah ?: g_pass.th)); break;
    case 2: PD("Z %llu draw skipped: both faces culled", g_stat_pass); break;
    case 3: RED_ONCE(158, "vertex stream %d's buffer %#llx is in no memory pool; draw skipped", arg, (unsigned long long)S.vbuf[arg].address);
        PD("Z %llu draw skipped: stream %d range %#llx+%llu has no mapped vertex binding", g_stat_pass, arg, (unsigned long long)S.vbuf[arg].address, (unsigned long long)S.vbuf[arg].size); break;
    case 4: { static int n; if (n++ < 8) MLOG("[RED] primitive type %d not implemented (vertex %s hull %s domain %s fragment %s; draw skipped)", arg,
        pr->sh[0] ? pr->sh[0]->key : "-", pr->sh[3] ? pr->sh[3]->key : "-", pr->sh[4] ? pr->sh[4]->key : "-", pr->sh[1] ? pr->sh[1]->key : "-");
        PD("Z %llu draw skipped: primitive type %d", g_stat_pass, arg); break; }
    case 5: RED_ONCE(34, "occlusion query counting began in a pass without a visibility buffer (the first reset happened mid-pass); that pass's samples are not counted"); break;
    case 6: RED_ONCE(35, "visibility slots exhausted"); break;
    case 7: MLOG("occlusion queries: draws between a samples-passed report and the next reset are not counted (first in pass %llu)", g_stat_pass); break;
    }
}
static id feo_more_depth(int override) {
    unsigned saved = S.ds.df;
    if (override) S.ds.df = 8;
    id state = dss_get(R.rt.depth ? g_pass.hd : 0, R.rt.depth ? g_pass.hs : 0);
    if (override) S.ds.df = saved;
    return state;
}
static void feo_more_far(NSUInteger tw, NSUInteger th, int use, NSUInteger *x, NSUInteger *y) {
    rpa_draw_far(tw, th, R.has_sc, &R.sc, S.has_vp, S.vp[0], use, x, y);
}
static int feo_more_replay_thread(void) { return pc_tp() == g_pc_rep_tp; }
typedef struct {
    const nvn_refl *vertex; __unsafe_unretained NvShader *vs; const char *key;
    const trst_ent *restart; const uint8_t *map; feo_masked range; uint64_t pool;
    uint32_t used, bias, mask; int replay, split, stage;
    uint8_t checked, clamp, far, dbnd, discard, depth_clamp, cull, front, mode, offset, dt, dw;
} feo_more_request;
const struct {
    typeof(&g_enc_pso) pso; typeof(&g_enc_dss) dss; typeof(&g_draw_cur_ds) current;
    uint64_t *ds_pass; int *ds_dirty; typeof(g_ed) *dynamic; unsigned *dirty;
    const int *slice, *lo, *layer; int *applied; const NSUInteger *tw, *th, *aw, *ah;
    const int *origin, *wide, *mesh, *geometry, *pv, *pull, *faces, *merged;
    typeof(&g_geo_vrange) vrange; _Atomic uint64_t *hybrid;
    const int *counting, *need, *attached; int *visibility; uint32_t *used; int *slot;
    uint64_t *pass; const uint64_t *serial; typeof(&g_vis) buffer; vis_slot **slots; int *len, *cap;
    uint64_t *unseen, *draws, *barrier; const uint64_t *fb; int *labels; char *key; int *force;
    uint16_t *writes; const uint8_t *omit; typeof(&R.rt.depth) depth; const int *hd, *hs;
    uint32_t *dx, *dy, *sx, *sy; const int *late; int *vdraws;
    typeof(&g_geo_program) geo; const uint64_t *indirect, *indices, *bytes, *args; const uint32_t *count, *base;
    typeof(&feo_more_diagnostic) diagnostic; typeof(&feo_more_depth) state; typeof(&feo_more_far) far;
    typeof(&feo_more_replay_thread) replay, origin_ll, label, dump, stencil;
    typeof(&feo_draw_dynamic) raster; const void *api; typeof(&pull_bind) bind_pull;
    typeof(&bind_vbufs_ex) bind_vertex; typeof(&vconv_bind) convert; typeof(&draw_stages) stages;
    typeof(&feo_draw_bind) bind; typeof(&draw_passdump_cold) log; typeof(&fbd_draw_note) note;
    typeof(&fsm_run) merge; typeof(&draw_pass_end) end; typeof(&mtk_encode) task;
    typeof(&geo_mesh_encode) mesh_draw; typeof(&pv_mesh_encode) pv_draw; typeof(&wl_encode) line;
    typeof(&draw_issue) issue; typeof(&pm_mark_draw) mark;
    typeof(&udc_note_draw) attachments; typeof(&swrite_note) writes_note; typeof(&order_note) order;
} feo_more_render = {
    &g_enc_pso, &g_enc_dss, &g_draw_cur_ds, &g_draw_cur_ds_pass, &g_dss_dirty, &g_ed, &g_ed_dirty,
    &g_rp.sm_pass, &g_rp.sm_lo, &g_rp.sm_cur, &g_rp.sm_applied, &g_pass.tw, &g_pass.th, &g_rp_aw, &g_rp_ah,
    &g_queue_origin_ll, &g_wl.on, &g_mtk.on, &g_geo_mesh.on, &g_pvm.on, &g_draw_cur_pull, &g_rp.fsp_pass, &g_fsm_na,
    &g_geo_vrange, &g_hy_draws, &g_vis_counting, &g_vis_need, &g_rp.has_vis, &g_rp.vis, &g_vis_n, &g_vis_cur,
    &g_vis_cur_pass, &g_pass.serial, &g_vis, &g_vs, &g_nvs, &g_vscap, &g_vis_unseen, &g_stat_draw, &g_ua_rp_bar,
    &g_fb_bar, &g_el_draws, g_el_key, &g_kd_force, &g_rp.att_wrote, &g_pass.dup_omit, &R.rt.depth, &g_pass.hd, &g_pass.hs,
    &g_rp.ds_dw, &g_rp.ds_dh, &g_rp.ds_sw, &g_rp.ds_sh, &g_rp.late_res, &g_rp.vdraws,
    &g_geo_program, &g_tess_ind, &g_geo_indices, &g_geo_index_bytes, &g_geo_args, &g_geo_count, &g_draw_binst,
    feo_more_diagnostic, feo_more_depth, feo_more_far, feo_more_replay_thread, vp_origin_ll, enc_label_on, passdump, stencil_draw_may_write,
    feo_draw_dynamic, &draw_dynamic_api, pull_bind, bind_vbufs_ex, vconv_bind, draw_stages, feo_draw_bind, draw_passdump_cold, fbd_draw_note,
    fsm_run, draw_pass_end, mtk_encode, geo_mesh_encode, pv_mesh_encode, wl_encode, draw_issue, pm_mark_draw,
    udc_note_draw, swrite_note, order_note
};
_Static_assert(sizeof(feo_more_render) == 90*8 && sizeof(feo_more_request) == 112 &&
    sizeof(vis_slot) == 16 && sizeof(MTLScissorRect) == 32 && NVN_POLYGON_MODE_FILL == 2 &&
    MTLPrimitiveTypePoint == 0 && MTLPrimitiveTypeLine == 1 && MTLPrimitiveTypeLineStrip == 2 &&
    MTLPrimitiveTypeTriangle == 3 && MTLPrimitiveTypeTriangleStrip == 4, "draw finish ABI");
extern void feo_more_draw(const feo_more_request *, __unsafe_unretained id, __unsafe_unretained NvProg *,
    __unsafe_unretained id, const p_draw *, const p_draw_idx *, const int8_t *);
"#;

const FINISH: &str = r#"    feo_more_request request = {
        vertex, pr->sh[0], pr->sh[1] ? pr->sh[1]->key : NULL, tr, draw_lmap, {mdx, sib_ig, sib_il}, draw_pgen,
        vused, vbuf_bias, raster_mask, is_rep, pm_split, pr->sh[0] && pr->sh[0]->stage == 4 ? 4 : 0,
        sb_checked, bc, pr->sh[0] && pr->sh[0]->rf.pos_far && !pr->sh[2] && !pr->sh[3] && !pr->sh[4],
        !!S.dbnd.on, !!S.rast_discard, !!S.depth_clamp, S.poly.cull, S.poly.front, S.poly.mode, S.poly.offset_en, S.ds.dt, S.ds.dw
    };
    feo_more_draw(&request, en, pr, ps, dw, di, &pr->c_sw);
}
"#;
