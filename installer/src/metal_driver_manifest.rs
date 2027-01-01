//! Manifest ingestion, shader metadata and function specialization.
//! Keep the renderer's file handles, autorelease pools and teardown.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static BOOL table_head_ok(",
        "static NSUInteger shmap_parse_bytes(",
        r#"typedef struct {
    NSString *__unsafe_unretained game, *__unsafe_unretained inputs;
    NSMutableSet *__unsafe_unretained full;
    NSDictionary *__unsafe_unretained extents;
} feo_manifest_tables_t;
_Static_assert(sizeof(feo_manifest_tables_t) == 32, "Unexpected shader table ABI");
extern BOOL table_head_ok(NSString *, NSString *);
extern feo_manifest_tables_t feo_manifest_tables(NSString *, NSString *, const char *, NSData *(*)(NSString *));
"#,
    )?;
    splice(
        src,
        "    // The library's stamp (inputs.tsv",
        "    if (!st_inputs) MLOG(",
        r#"    feo_manifest_tables_t tables = feo_manifest_tables(shmap_path, msl_dir, DMSH_CHAIN, msl_data);
    NSString *st_game = tables.game, *st_inputs = tables.inputs;
"#,
    )?;
    splice(
        src,
        "    NSString *cp = [[shmap_path stringByDeletingLastPathComponent]",
        "static void msl_sib_tables_load(",
        r#"    if (tables.full) { *c1_set = tables.full; *c1_valid = 1; }
    else MLOG("[RED] %sc1_full.tsv is stale or missing (its header must name this library's chain and inputs; a full dmsh_build.py run makes it); every c1 gets its own 64 KiB", is_sib ? "sibling " : "");
    if (tables.extents) {
        *cb_ext = tables.extents;
        MLOG("%suniform read extents: %lu shaders (cb_extent.tsv)", is_sib ? "sibling " : "", (unsigned long)tables.extents.count);
    } else MLOG("%scb_extent.tsv is stale or missing: uniform reads are taken to reach the whole binding", is_sib ? "sibling " : "");
}
"#,
    )?;
    splice(
        src,
        "static NSString *pso_user_path(void) {",
        "static _Atomic int g_warm_capped;",
        r#"extern NSString *pso_user_path(void);
extern NSString *feo_manifest_seed(NSString *);
extern NSString *pso_manifest_downloaded_path(void);
extern NSData *pso_manifest_read_data(NSString *);
extern NSString *pso_manifest_read(NSString *);
static NSString *pso_manifest_seed_path(void) { return feo_manifest_seed(g_shmap_path); }
static FILE *g_pso_user; static int g_pso_user_checked;
typedef struct { uint64_t h1, h2; } pso_seen_slot;
typedef struct { pso_seen_slot *slots; size_t cap, n; int initialized; } feo_manifest_seen;
_Static_assert(sizeof(pso_seen_slot) == 16 && sizeof(feo_manifest_seen) == 32 && sizeof(z_stream) == 112,
    "Unexpected manifest or zlib ABI");
static feo_manifest_seen g_manifest_seen;
#define g_pso_seen g_manifest_seen.slots
#define g_pso_seen_cap g_manifest_seen.cap
#define g_pso_seen_n g_manifest_seen.n
#define g_pso_seen_init g_manifest_seen.initialized
static void pso_seen_reset(void) {
    free(g_pso_seen);
    g_manifest_seen = (feo_manifest_seen){0};
}
extern FILE *feo_manifest_file(FILE **, int *);
extern void feo_manifest_record(feo_manifest_seen *, NSString *, int, FILE *, const char *);
static FILE *pso_user_file(void) { return feo_manifest_file(&g_pso_user, &g_pso_user_checked); }
"#,
    )?;
    splice(
        src,
        "    if (!g_pso_seen_init) {",
        "// A library's name for the pipeline archive's index",
        r#"    int limited = atomic_load(&g_warm_capped) || atomic_load(&g_warm_budget_stop);
    feo_manifest_record(&g_manifest_seen, g_shmap_path, limited, f, line);
}
"#,
    )?;
    splice(src, "static NSString *pso_user_path(void);", "\n", "")?;
    splice(
        src,
        "static inline uint32_t fn_off_bz(",
        "static MTL4MeshRenderPipelineDescriptor *mtk_desc4(",
        "",
    )?;
    splice(
        src,
        "static void fc_set_bool(",
        "static MTL4SpecializedFunctionDescriptor *fn4_spec_desc(",
        r#"_Static_assert(MTLDataTypeBool == 53 && MTLDataTypeInt == 29 && MTLDataTypeUInt == 33, "Unexpected function constant types");
extern void feo_manifest_constant(MTLFunctionConstantValues *, const void *, NSUInteger, NSUInteger, uint32_t);
static void fc_set_bool(MTLFunctionConstantValues *cv, NSUInteger idx, BOOL v) {
    feo_manifest_constant(cv, &g_fc_key, idx, MTLDataTypeBool, v);
}
static void fc_set_int(MTLFunctionConstantValues *cv, NSUInteger idx, int v) {
    feo_manifest_constant(cv, &g_fc_key, idx, MTLDataTypeInt, (uint32_t)v);
}
static void fc_set_uint(MTLFunctionConstantValues *cv, NSUInteger idx, uint32_t v) {
    feo_manifest_constant(cv, &g_fc_key, idx, MTLDataTypeUInt, v);
}
"#,
    )?;
    splice(
        src,
        "static uint32_t fc_host_mask(",
        "static void fc_set_mwa(",
        r#"_Static_assert(DMSH_BORDER_FC == 216 && DMSH_BLEND_ZERO_FC == 217 && DMSH_BLEND_ROUND_FC == 221 &&
    DMSH_BIAS_Z0_FC == 222 && DMSH_POOL_MARK_FC == 218 && DMSH_SPARSE_OFF_FC == 219 &&
    DMSH_SB_FITS_FC == 223 && DMSH_GMEM_WIDE_FC == 236 && DMSH_MWA_FC == 220 &&
    DMSH_BLEND_FC_DYNAMIC == (1u << 31), "Unexpected shader function constant indices");
extern uint32_t fc_host_mask(NSDictionary *);
extern void feo_manifest_defaults(MTLFunctionConstantValues *, const void *, uint32_t, int (*)(void));
extern MTLFunctionConstantValues *feo_manifest_specialize(MTLFunctionConstantValues *, const void *, uint32_t, uint64_t, uint32_t, int (*)(void));
"#,
    )?;
    splice(
        src,
        "    if (hm & FC_HOST_BZ) fc_set_uint(cv,",
        "    return fn_spec(lib, name, cv, e);",
        "    feo_manifest_defaults(cv, &g_fc_key, hm, mwa_on);\n",
    )?;
    splice(
        src,
        "        uint32_t sbm = (hm & FC_HOST_SB_FITS) ?",
        "        o->cv = cv; o->d4 = fn4_spec_desc(ld, cv);",
        r#"        cv = feo_manifest_specialize(cv, &g_fc_key, hm, off, sb_mask, mwa_on);
        if (!cv) { o->none = 1; return nil; }
"#,
    )?;
    splice(
        src,
        "static NSString *side_entry(id side,",
        "NSString *key, NSString *own) {",
        r#"extern uint32_t *feo_manifest_extents(NSDictionary *, NSString *, uint32_t *);
static NSString *side_entry(id side, "#,
    )?;
    splice(
        src,
        "    NSString *ext = cb_ext[[pc hasSuffix:",
        "    return o;\n}\n// The part of uniform slot",
        "    o->cb_ext = feo_manifest_extents(cb_ext, pc, &o->sb_ro);\n",
    )?;
    splice(
        src,
        "static int stage_of(NSString *stage) {",
        "#define NVN_RT_RANGE_RO_IMPL 1",
        r#"_Static_assert(NVN_RT_RESOURCE_STAGE == 6, "Unexpected ray tracing stage");
extern int stage_of(NSString *);
"#,
    )?;
    splice(
        src,
        "static int sparse_stage_ids(",
        "static void sparse_desc_stages(",
        r#"extern int feo_manifest_sparse(nvn_hmap *, os_unfair_lock *, MTL4FunctionDescriptor *__unsafe_unretained *,
    int (*)(MTL4FunctionDescriptor *), uint64_t (*)(MTL4FunctionDescriptor *), int);
static int sparse_stage_known_bad(MTL4FunctionDescriptor *f0, MTL4FunctionDescriptor *f1, MTL4FunctionDescriptor *f2) {
    MTL4FunctionDescriptor *__unsafe_unretained functions[] = {f0, f1, f2};
    return feo_manifest_sparse(&g_sparse_bad, &g_sparse_bad_lock, functions, fd_sparse_off_true, fn_id, 0);
}
static void sparse_stage_mark_bad(MTL4FunctionDescriptor *f0, MTL4FunctionDescriptor *f1, MTL4FunctionDescriptor *f2) {
    MTL4FunctionDescriptor *__unsafe_unretained functions[] = {f0, f1, f2};
    feo_manifest_sparse(&g_sparse_bad, &g_sparse_bad_lock, functions, fd_sparse_off_true, fn_id, 1);
}
"#,
    )?;
    splice(
        src,
        "static int arch_prep_fn(",
        "// Stage kinds present in an archive",
        r#"extern int feo_manifest_prepare(MTL4PipelineDescriptor *, id<MTLFunction> __strong *,
    id<MTLFunction> (*)(id<MTLLibrary>, NSString *, MTLFunctionConstantValues *, NSError **), int (*)(NSError *));
static int arch_prep_desc(MTL4PipelineDescriptor *d, id<MTLFunction> __strong keep[3]) {
    return feo_manifest_prepare(d, keep, dev_fn, err_compiler_died);
}
"#,
    )?;
    splice(
        src,
        "static MTL4PipelineDescriptor *mtl4_desc_sparse_off_false(",
        "// Archive lookup that falls back",
        r#"extern MTL4PipelineDescriptor *feo_manifest_fallback(MTL4PipelineDescriptor *, int (*)(MTL4FunctionDescriptor *),
    MTL4FunctionDescriptor *(*)(MTL4FunctionDescriptor *));
static MTL4PipelineDescriptor *mtl4_desc_sparse_off_false(MTL4PipelineDescriptor *d) {
    return feo_manifest_fallback(d, fd_sparse_off_true, fd_sparse_off_false);
}
"#,
    )?;
    splice(
        src,
        "static int fn_ids(MTL4PipelineDescriptor *d,",
        "static int fn_busy(",
        r#"extern int feo_manifest_ids(MTL4PipelineDescriptor *, uint64_t *, uint64_t (*)(MTL4FunctionDescriptor *));
static int fn_ids(MTL4PipelineDescriptor *d, uint64_t k[3]) { return feo_manifest_ids(d, k, fn_id); }
"#,
    )?;
    splice(
        src,
        "static void sparse_desc_stages(",
        "static void arch_pkg_drop_superseded(",
        r#"extern int feo_manifest_sparse_desc(MTL4PipelineDescriptor *, int,
    int (*)(MTL4FunctionDescriptor *, MTL4FunctionDescriptor *, MTL4FunctionDescriptor *),
    void (*)(MTL4FunctionDescriptor *, MTL4FunctionDescriptor *, MTL4FunctionDescriptor *));
static int sparse_desc_known_bad(MTL4PipelineDescriptor *d) {
    return feo_manifest_sparse_desc(d, 0, sparse_stage_known_bad, sparse_stage_mark_bad);
}
static void sparse_desc_mark_bad(MTL4PipelineDescriptor *d) {
    feo_manifest_sparse_desc(d, 1, sparse_stage_known_bad, sparse_stage_mark_bad);
}
"#,
    )
}
