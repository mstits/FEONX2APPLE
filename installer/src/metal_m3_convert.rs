// SPDX-License-Identifier: MIT
//! Keep Metal object acquisition and the encoder's inlined negative check
//! next to NvShader. Rust plans the conversions and owns cache mutations.
use super::splice;
use anyhow::Result;

const VARIANTS: &str = r#"extern MTLVertexFormat vfmt_for_ct(MTLVertexFormat, int, int);
extern int vin_cpu(void);
static os_unfair_lock g_vin_lock = OS_UNFAIR_LOCK_INIT, g_pull_lock = OS_UNFAIR_LOCK_INIT;
static uint64_t g_vin_loaded, g_vin_failed, g_vin_psos;
typedef struct {
    os_unfair_lock *lock;
    int8_t *status;
    id<MTLFunction> __strong *entry, *wide;
    const char *key;
    uint64_t *loaded, *failed;
    NSUInteger arg_len;
    int bindings, abi;
} feo_variant;
extern id<MTLFunction> feo_m3_variant(NvShader *, const feo_variant *, int);
id<MTLLibrary> feo_m3_load_side(NvShader *vs, int pull, NSError **e) {
    size_t n = strlen(vs->key);
    NSString *path = [NSString stringWithFormat:@"%@/%.*s_%s.metallib", msl_dir_at(vs->msl_lib),
                      (int)(n > 2 ? n - 2 : n), vs->key, pull ? "bp" : "bv"];
    return lib_from_file(path, e);
}
id<MTLFunction> feo_m3_side_entry(NvShader *vs, id<MTLLibrary> lib, int kind, NSError **e) {
    NSString *name = kind == 2 ? vs->wlentry ?: [NSString stringWithFormat:@"%@_wl", vs->ventry]
                               : (kind ? vs->pentry : vs->vinentry) ?: vs->ventry;
    return fn_load(lib, name, e);
}
static id<MTLFunction> vertex_side_fn(NvShader *vs, int pull, int prefetch) {
    feo_variant v = {pull ? &g_pull_lock : &g_vin_lock, pull ? &vs->pfn_state : &vs->vfn_state,
        pull ? &vs->pfn : &vs->vfn, pull ? &vs->wlfn : NULL, vs->key, &g_vin_loaded, &g_vin_failed,
        vs->arg_len, vs->rf.nb, vs->rf.abi};
    return feo_m3_variant(vs, &v, prefetch);
}
static id<MTLFunction> vin_fn(NvShader *vs) { return vs->rf.has_vin && !vin_cpu() ? vertex_side_fn(vs, 0, 0) : nil; }
int feo_m3_shadow(NvShader *vs) { return vin_fn(vs) != nil; }
static void pull_load(NvShader *vs) { vertex_side_fn(vs, 1, 1); }
static id<MTLFunction> pull_fn(NvShader *vs) { return vs->has_pull && !vs->layer_out ? vertex_side_fn(vs, 1, 0) : nil; }
enum { VIN_SHADOW = 1, VIN_NATIVE_I2F = 2 };
extern int feo_vertex_class(const void *, int, int);
extern int feo_m3_route(NvShader *, const void *, int, const pso_key *, int, int, int);
extern int feo_m3_wanted(const void *, const pso_key *, int);
static int vin_ct(const nvn_refl *rf, int v, int f, int on) { return feo_vertex_class(&rf->v[v], f, on); }
static int vconv_wanted(const nvn_refl *rf, int v, const pso_key *k, int on) { return feo_m3_wanted(&rf->v[v], k, on); }
static int vin_on(NvShader *vs, const pso_key *k, int tf) {
    return feo_m3_route(vs, vs->rf.v, vs->rf.nv, k, vs->rf.has_vin, tf, 0);
}
static int pull_conversion(NvShader *vs, const pso_key *k) {
    return vs->has_pull && !vs->layer_out && feo_m3_route(vs, vs->rf.v, vs->rf.nv, k, vs->rf.has_vin, 0, 1);
}
"#;

const CACHE: &str = r#"extern void vk_gpu_write_ranges(const uint64_t *, const uint64_t *, int);
extern void feo_m3_vk_write(uint64_t, uint64_t);
static void vk_gpu_write(uint64_t dst, uint64_t n) { feo_m3_vk_write(dst, n); }
extern void vk_free(void *);
extern void vk_sweep(void);
extern uint64_t vk_get(const vk_key *, uint64_t, uint64_t);
static int feo_m3_conversion_hazard(uint64_t lo, uint64_t hi) { return g_sbw_over || sbw_hits(lo, hi) || gw_live(lo, hi); }
void *feo_m3_create_conversion(size_t size, float **out) {
    id<MTLBuffer> b = [g_dev newBufferWithLength:size options:MTLResourceStorageModeShared];
    *out = b.contents;
    return (__bridge_retained void *)b;
}
uint64_t feo_m3_keep_conversion(id<MTLBuffer> b) { res_add(b); return b.gpuAddress; }
void feo_m3_release_conversion(void *p) { defer_obj_release((__bridge_transfer id)p); }
float *feo_m3_stage_conversion(size_t size, uint64_t *gpu) {
    id<MTLBuffer> b;
    size_t offset = arena_alloc(size, &b);
    *gpu = b.gpuAddress + offset;
    return (float *)((uint8_t *)b.contents + offset);
}
"#;

const DRAW: &str = r#"typedef struct {
    uint64_t addr, size, serial, v0, nv, nt;
    uint32_t fmt, off, stride;
    uint64_t gpu;
} feo_recent_conversion;
static feo_recent_conversion g_vconv[64];
static uint32_t g_vconv_next;
static uint64_t g_vconv_sub;
const struct {
    const feo_vertex_state *vertex;
    const uint64_t *serial;
    const unsigned *prefix_mask;
    const uint64_t *prefix;
    _Atomic int *warnings;
    feo_ir_cache *index;
    nvn_hmap *map;
    vk_ent **list;
    int *len;
    uint64_t *bytes, *lo, *hi, *swept, *reused, *made, *dropped, *reasons;
    feo_recent_conversion *recent;
    uint32_t *next;
    uint64_t *sub, *converted, *whole;
    int (*pending)(uint64_t, uint64_t), (*gpu_write)(uint64_t, uint64_t);
    void (*statistics)(void);
    void (*bind)(id<MTL4RenderCommandEncoder>, NSUInteger, uint64_t);
} feo_m3_conversion = {
    &feo_vertex, &g_sub_serial, &g_vbuf_prefix_mask, g_vbuf_prefix_bytes, g_red_once, &feo_ir,
    &g_vk, g_vk_list, &g_vk_n, &g_vk_bytes, &g_vk_lo, &g_vk_hi, &g_vk_swept, &g_vk_reused,
    &g_vk_made, &g_vk_dropped, g_vk_why, g_vconv, &g_vconv_next, &g_vconv_sub,
    &g_vc_conv, &g_vc_whole, pend_hits, feo_m3_conversion_hazard, vc_stat, enc_r_vbuf
};
_Static_assert(sizeof(feo_m3_conversion) == 208 && sizeof(feo_variant) == 72 &&
    sizeof(feo_recent_conversion) == 72 && offsetof(feo_recent_conversion, gpu) == 64 &&
    sizeof(vk_key) == 56 && sizeof(vk_ent) == 192 && offsetof(vk_ent, lo) == 80 &&
    offsetof(vk_ent, span) == 160 && offsetof(vk_ent, strikes) == 184 &&
    offsetof(pso_key, attr) == 136 && VK_MAX == 1024 && VCONV_SLOT0 == 1 && VCONV_MAX == 12,
    "Metal vertex conversion ABI");
extern int feo_m3_bind_conversions(id<MTL4RenderCommandEncoder>, NvShader *, const void *, int, int, int,
                                   const p_draw *, const p_draw_idx *, int);
static inline __attribute__((always_inline)) void vconv_bind(__unsafe_unretained id<MTL4RenderCommandEncoder> en,
        __unsafe_unretained NvShader *vs, int tf, const p_draw *dw, const p_draw_idx *di) {
    int replay = pc_tp() == g_pc_rep_tp;
    int cached = replay && vs->vc_vgen == g_vattr_gen && vs->vc_tf == (uint8_t)(tf != 0) && !vs->vc_any;
    if (__builtin_expect(g_vconv_sub == g_sub_serial && cached, 1)) return;
    int any = feo_m3_bind_conversions(en, vs, vs->rf.v, vs->rf.nv, vs->rf.has_vin, tf, dw, di, cached);
    if (replay) { vs->vc_vgen = g_vattr_gen; vs->vc_tf = tf != 0; vs->vc_any = (uint8_t)any; }
}
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static MTLVertexFormat vfmt_for_ct(",
        "enum { IR_MAX = ",
        VARIANTS,
    )?;
    splice(
        src,
        "static int vc_on(void) {",
        "static void ir_clear(void) {",
        "extern int vc_check(void);\n",
    )?;
    splice(
        src,
        "// Smallest and largest index of a direct indexed draw",
        "enum { VK_MAX = ",
        "extern int ix_range(const p_draw_idx *, uint32_t *, uint32_t *);\n",
    )?;
    splice(
        src,
        "static const uint64_t VK_BYTES = ",
        "typedef struct { uint64_t addr, size, v0, nv, nt;",
        "",
    )?;
    splice(
        src,
        "static int vk_min(void) {",
        "static void vc_stat(void) {",
        CACHE,
    )?;
    splice(
        src,
        "static void vconv_note(int f, int ct) {",
        "_Static_assert(sizeof(pso_key) == 424",
        DRAW,
    )
}
