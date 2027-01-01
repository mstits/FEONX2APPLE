// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Ordered writes reuse the renderer's resident arena and encoder.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "void mtl_sub_update(const void *data, uint64_t dst, uint64_t n) {",
        "static void post(post_op o) {",
        r#"_Static_assert(SUB_HAZ_STORAGE == 3 && UBD_MAX == 512 && sizeof(ubd_ent) == 56 &&
    sizeof(arena_at) == 24 && sizeof(upd_ent) == 32, "Metal inline writes");
static int feo_m1_blit_active(void) { return g_blit != nil; }
const struct {
    upd_ent **descriptors;
    uint32_t **updates;
    int *count;
    ubd_ent *entries;
    int *len, *alias, *overflow;
    uint64_t *version, *deferred, *handles, *epoch;
    int (*open)(void), (*lazy)(void), (*blit)(void), (*enabled)(void);
    typeof(&arena_sub_take) reserve;
    typeof(&ubd_note_phys) note;
    typeof(&ubd_hits_scan) hits;
    typeof(&ubd_pf_add) add;
    typeof(&sub_haz_span) hazard;
    typeof(&rc_write) write;
    typeof(&post_shadow_wb) shadow;
    typeof(&pend_add) pending;
} feo_m1_upload = {
    &g_upd, &g_pend_upd, &g_nupd, g_ubd, &g_nubd, &g_ubd_has_alias, &g_ubd_cov_over,
    &g_ubd_ver, &g_ubd_deferred, &g_hu_gen, &g_mdx_epoch, enc_open, ubd_lazy, feo_m1_blit_active, ubd_on,
    arena_sub_take, ubd_note_phys, ubd_hits_scan, ubd_pf_add, sub_haz_span, rc_write, post_shadow_wb, pend_add
};
_Static_assert(sizeof(feo_m1_upload) == 23 * sizeof(void *), "Metal write callbacks");
void feo_m1_encode_copy(uint64_t dst, uint64_t n, void *db, uint64_t off, void *src, size_t start) {
    enc_b_copy_buffer(blit_buf(0, 0, dst, dst + n), (__bridge id<MTLBuffer>)src, start, (__bridge id<MTLBuffer>)db, off, n);
}
void feo_m1_fill_byte(uint64_t dst, uint64_t n, void *db, uint64_t off, uint8_t value) {
    [blit_buf(0, 0, dst, dst + n) fillBuffer:(__bridge id<MTLBuffer>)db range:NSMakeRange(off, n) value:value];
}
void *feo_m1_pattern(size_t n, uint32_t value, size_t *off) {
    id<MTLBuffer> pat;
    *off = arena_alloc(n, &pat);
    memset_pattern4((uint8_t *)pat.contents + *off, &value, n);
    return (__bridge_retained void *)pat;
}
extern void mtl_sub_update(const void *, uint64_t, uint64_t);
extern void mtl_sub_fill(uint64_t, uint64_t, uint32_t);
extern void feo_m1_fill(uint64_t, uint64_t, uint32_t, void *, uint64_t);
static void sub_fill_buffer(uint64_t dst, uint64_t n, uint32_t value, void *db, uint64_t dof) {
    feo_m1_fill(dst, n, value, db, dof);
}

"#,
    )
}
