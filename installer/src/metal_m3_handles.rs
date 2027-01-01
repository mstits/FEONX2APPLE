// SPDX-License-Identifier: MIT
//! Queue-relative descriptor handles. Never cache an already rebased word
//! in a command list, since a replay can inherit different pools.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// Resolve the hardware's relative IDs at use",
        "// Argument blocks are valid by generation",
        r#"_Static_assert(NVN_RESOURCE_STAGES == 7 && NTEX == 256 && NVN_SEPTEX_SLOT0 == 128 &&
    DMSH_C2_ROW == 8 && DMSH_C2_TEX == 0x20 && DMSH_C2_SEPTEX == 0x168 && DMSH_C2_SAMP == 0x568 &&
    DMSH_C2_SEP_SLOTS == 128 && DMSH_C2_IMG_SLOTS == 8, "Unexpected descriptor handle table");
typedef struct {
    const uint64_t (*tex)[NTEX], (*samp)[128], (*img)[32];
    const int *tex_base, *samp_base;
} feo_m3_handle_tables;
static const feo_m3_handle_tables feo_m3_resource_slots = { S.tex, S.samp, S.img, &S.tex_base, &S.samp_base };
extern uint64_t feo_m3_bound(uint64_t, int, int);
extern uint64_t feo_m3_texture(const feo_m3_handle_tables *, int, unsigned);
extern uint64_t feo_m3_image_slot(const feo_m3_handle_tables *, int, unsigned);
extern uint64_t feo_m3_c2(const feo_m3_handle_tables *, int, unsigned);
extern int feo_m3_zero_slot(int, const _Atomic uint64_t *);
static inline uint64_t bound_handle(uint64_t h) { return feo_m3_bound(h, S.tex_base, S.samp_base); }
static inline int bound_samp_id(uint64_t h) {
    int sid = (int)(h >> 20);
    return sid || !h ? sid : SAMP_POOL_ZERO;
}
static inline int tex_slot0_id(void) { return feo_m3_zero_slot(S.tex_base, g_tser); }
static inline int bound_tex_id(uint64_t h) {
    if (!h) return -1;
    int tid = (int)(h & 0xfffff);
    return tid ? tid : tex_slot0_id();
}
static inline uint64_t bound_tex(int stage, int reg) { return feo_m3_texture(&feo_m3_resource_slots, stage, reg); }
static inline uint64_t bound_img(int stage, int reg) { return feo_m3_image_slot(&feo_m3_resource_slots, stage, reg); }
static uint64_t c2_handle(int stage, unsigned b) { return feo_m3_c2(&feo_m3_resource_slots, stage, b); }
"#,
    )?;
    splice(
        src,
        "static inline void args_dirty_all(void) {",
        "static inline void cbsize_dirty_all(",
        r#"extern void feo_m3_dirty_all(uint64_t *, uint64_t *const *, uint64_t *);
static inline void args_dirty_all(void) {
    static uint64_t *const columns[] = { g_args_gen, g_args_bind_gen, g_args_ngen, g_args_other_gen,
        g_img_gen, g_as_gen, g_tex_gen, g_samp_gen, g_ssbo_gen, g_args_ubd_ugen };
    feo_m3_dirty_all(&g_args_seq, columns, g_push_gen);
}
"#,
    )?;
    Ok(())
}
