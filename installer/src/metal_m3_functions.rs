// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Preserve the host's ARC slots, reset hooks and compiler gates. Rust owns
//! function construction, shader selection, cache keys and program lookup.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void fc_record(",
        "_Static_assert(MTLDataTypeBool",
        r#"extern NSDictionary<NSNumber *, NSArray *> *fc_lookup(MTLFunctionConstantValues *);
"#,
    )?;
    splice(
        src,
        "static MTL4SpecializedFunctionDescriptor *fn4_spec_desc(",
        "// Metal compiler workarounds",
        r#"static int pso4_compiler(void);
extern void feo_m3_drop_variants(void *);
@interface FeoFunctionVariants : NSObject
@property(nonatomic) void *variants;
@end
@implementation FeoFunctionVariants
- (void)dealloc { feo_m3_drop_variants(_variants); }
@end
static NSError *feo_m3_missing_entry(NSString *name) {
    return [NSError errorWithDomain:@"dm" code:1 userInfo:@{NSLocalizedDescriptionKey:
        [NSString stringWithFormat:@"no function %@ in the library", name]}];
}
"#,
    )?;
    splice(
        src,
        "// Loads an entry point from lib and records its Metal 4 descriptor",
        "static id<MTLComputePipelineState> cps_new(id<MTLFunction> f, NSError **e);",
        r#"const struct {
    const void *key;
    os_unfair_lock *lock;
    void *constants;
    MTLFunctionConstantValues *(*empty)(void);
    int (*workaround)(void), (*compiler)(void);
    id<MTLFunction> (*compile)(id<MTLLibrary>, NSString *, MTLFunctionConstantValues *, NSError **);
    NSError *(*missing)(NSString *);
} feo_m3_functions = {&g_fc_key, &g_fc_lock, &g_fc_map, fc_empty_cv, mwa_on, pso4_compiler, dev_fn, feo_m3_missing_entry};
_Static_assert(sizeof(feo_m3_functions) == 64 && FN_OFF_SB == 16 && FN_OFF_MASK == 63 &&
    FN_SPEC_BZ == 64 && FN_SPEC_ROP == 128, "Unexpected shader specialization ABI");
extern MTL4SpecializedFunctionDescriptor *fn4_spec_desc(MTL4LibraryFunctionDescriptor *, MTLFunctionConstantValues *);
extern id<MTLFunction> fn4_note(id<MTLFunction>, id<MTLLibrary>, NSString *, MTLFunctionConstantValues *);
extern MTL4FunctionDescriptor *fn4_of(id<MTLFunction>);
extern MTL4FunctionDescriptor *fn4_of_b(id<MTLFunction>, uint64_t);
extern MTL4FunctionDescriptor *fn4_of_b_sb(id<MTLFunction>, uint64_t, uint32_t);
extern id<MTLFunction> fn_load(id<MTLLibrary>, NSString *, NSError **);
extern id<MTLFunction> fn_dev(id<MTLFunction>);
extern id<MTLFunction> fn_dev_b(id<MTLFunction>, uint64_t);
extern id<MTLFunction> fn_dev_b_sb(id<MTLFunction>, uint64_t, uint32_t);
extern uint32_t fn_host_mask(id<MTLFunction>);
static int fn_has_pool_mark(id<MTLFunction> f) { return (fn_host_mask(f) & FC_HOST_POOL_MARK) != 0; }
"#,
    )?;
    splice(
        src,
        "// A vertex shader's entry point in one of its side libraries:",
        "// The part of uniform slot reg's binding",
        r#"static NSMutableSet<NSString *> *g_progpf_seen;
static NSDictionary *feo_m3_extents(uint8_t index) {
    MslSibLib *sib = index && index <= g_sib_libs.count ? g_sib_libs[index - 1] : nil;
    if (sib) msl_sib_tables_load(sib);
    return sib ? sib->cb_ext : g_cb_ext;
}
const struct {
    uint8_t (*index)(NSString *);
    NSString *(*directory)(uint8_t);
    NSDictionary *(*extents)(uint8_t);
    NSData *(*data)(NSString *);
    id<MTLLibrary> (*library)(NSString *, NSError **);
    void (*missing)(const char *);
    _Atomic int *zero;
    _Atomic uint32_t *generation;
    _Atomic int *loaded, *warning;
    void *cache, *seen;
    NSString *(*key)(NSString *, int, int);
    uint64_t (*now)(void), *libraries, *elapsed;
} feo_m3_shaders = {
    msl_lib_index, msl_dir_at, feo_m3_extents, msl_data, lib_from_file, shader_missing_note,
    &g_depth_zero, &g_depth_dev_gen, &g_vs_loaded, &g_red_once[85], &g_shcache, &g_progpf_seen,
    shcache_key, bp_now, &g_bp_lib_n, &g_bp_lib_ns
};
_Static_assert(sizeof(feo_m3_shaders) == 128 && GEO_CAPTURE_WORDS == 144 && sizeof(nvn_refl) == 408 &&
    offsetof(nvn_refl, nb) == 0 && offsetof(nvn_refl, abi) == 4 && offsetof(nvn_refl, b) == 16 &&
    offsetof(nvn_refl, sblen_fits) == 282 && offsetof(nvn_refl, may_discard) == 294 &&
    offsetof(nvn_refl, writes_smask) == 295 && offsetof(nvn_refl, writes_depth) == 304 &&
    sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, reg) == 4 && offsetof(nvn_rbind, aid) == 6 &&
    offsetof(nvn_rbind, n) == 10 && NVN_RB_SBUFP == 6 && NVN_RB_SBUFU == 16 && NVN_RB_GMEM == 28 &&
    NVN_RB_SBUFQ == 33, "Unexpected shader reflection ABI");
extern NSString *side_entry(id, NSString *, NSString *);
extern NvShader *shader_load_z(NSString *, int, int, int, uint32_t);
extern NvShader *shader_load(NSString *, int, int);
extern NvShader *shader_get_z(NSString *, int, int);
extern NvShader *shader_get(NSString *, int);
extern int progpf_first(NSString *);
"#,
    )?;
    splice(
        src,
        "// Private continuation accepts only B reflection",
        "#include \"nvn_raytrace_program.inc\"",
        "",
    )?;
    splice(
        src,
        "// The layer entry points of vertex shader vs as a shader of their own",
        "// A draw whose geometry stage has no function",
        r#"extern void prog_fold_gs(NvProg *);
"#,
    )?;
    splice(
        src,
        "static int builtin_has(",
        "static void up_mfx_read_color(",
        r#"extern int builtin_has(const char *);
"#,
    )?;
    splice(
        src,
        "static void *prog_get_ref(const prog_t *cp);",
        "// PROG_GET:",
        "extern void *prog_get_ref(const prog_t *);\n",
    )?;
    // Keep the optional shader-dump diagnostic in place. It shares the
    // existing platform file handling and the control-section lifetime.
    splice(
        src,
        "static void cs_ro_publish(",
        "            // DM_NVN_SHDUMP=directory:",
        r#"extern void cs_ro_publish(uint64_t, __unsafe_unretained NvProg *);
extern uint8_t prog_stage_mask(const prog_t *);
static void feo_m3_dump(const prog_t *p, unsigned i, NSString *k) {
"#,
    )?;
    splice(
        src,
        "            continue;\n        }\n        int st = stage_of(stage);",
        "// ---------- Descriptor pool:",
        r#"}
typedef struct { uint64_t serial, generation; uint8_t mask; } feo_m3_stage_cache;
static feo_m3_stage_cache g_m3_stage_cache[256];
const struct {
    const void *map;
    size_t count;
    void *builtins, *library;
    id<MTLLibrary> (*host)(const char *, NSError **);
    const prog_t **last;
    uint64_t *serial, *generation;
    void *object;
    feo_m3_stage_cache *cache;
    NvProg *(*restore)(uint64_t);
    void (*read)(void), (*load)(void);
    NSString *(*stage)(NSString *);
    int (*zero)(const prog_t *);
    void (*color)(NvShader *, const prog_t *, unsigned);
    void (*dump)(const prog_t *, unsigned, NSString *);
    int (*mode)(const char *, int), (*on)(int);
} feo_m3_programs = {
    k_nvn_builtin_map, sizeof k_nvn_builtin_map / sizeof *k_nvn_builtin_map, &g_builtin, &g_builtin_lib,
    host_lib, &g_pg_lp, &g_pg_lser, &g_pg_lgen, &g_pg_lpr, g_m3_stage_cache, rtp_restore, shmap_read_once,
    shmap_load, shader_stage, program_depth_zero, up_mfx_read_color, feo_m3_dump, sw_mode, sw_on
};
_Static_assert(sizeof(feo_m3_programs) == 152 && sizeof(feo_m3_stage_cache) == 24 &&
    sizeof(prog_t) == 112 && offsetof(prog_t, nstage) == 4 && offsetof(prog_t, serial) == 104 &&
    sizeof *k_nvn_builtin_map == 16 && PROG_ST_MESH == 64 && PROG_ST_UNKNOWN == 128, "Unexpected shader program ABI");

"#,
    )?;
    splice(
        src,
        "// name of lib specialized for the target classes cls",
        "// NVN's alpha test (",
        r#"_Static_assert(DMSH_UINT_FC == 208 && DMSH_SINT_FC == 224 && DMSH_LOGIC_FC == 200 &&
    DMSH_TYPED_ALPHA_FC == 232 && DMSH_TYPED_LOGIC_FC == 233 && DMSH_TYPED_DUAL_FC == 234 &&
    DMSH_TYPED_DEPTH_FC == 235, "Unexpected side shader ABI");
extern id<MTLFunction> side_spec(id<MTLLibrary>, NSString *, uint32_t, int, int, int, int, uint32_t, NSError **);
extern int fn_args_match(NvShader *, id<MTLFunction>);
extern id<MTLFunction> typed_fn(NvShader *, uint32_t, int, int, int, int, uint32_t);
"#,
    )?;
    splice(
        src,
        "// NVN's alpha test (",
        "#define PSO_WHOLE ",
        r#"extern id<MTLFunction> at_fn(NvShader *, id<MTLFunction>);
extern id<MTLFunction> lo_fn(NvShader *, id<MTLFunction>, uint32_t);
extern uint32_t feo_m3_alpha_key(NvShader *, const uint32_t *, const uint8_t *, uint32_t);
extern uint32_t feo_m3_logic_key(const pso_key *, NvShader *, int, uint32_t);
static inline int atest_on(void) { return S.color.alpha_func && S.color.alpha_func != NVN_ALPHA_FUNC_ALWAYS; }
static inline int lop_on(void) { return S.color.logic_op != NVN_LOGIC_OP_COPY; }
static uint32_t atest_key(NvShader *fs, const uint32_t cfmt[8], const uint8_t *lmap) {
    return feo_m3_alpha_key(fs, cfmt, lmap, S.color.alpha_func);
}
static uint32_t lop_key(const pso_key *k, NvShader *fs, int merged) {
    return feo_m3_logic_key(k, fs, merged, S.color.logic_op);
}
static _Atomic int g_rop_on = -1, g_rop_f16_ov = -2;
static struct { uint64_t gpu, pass; uint32_t words[2]; } g_m3_alpha, g_m3_blend;
static struct { uint64_t gpu, pass; uint32_t words[36]; } g_m3_logic;
static struct { uint64_t gpu, pass; uint32_t words[8]; } g_m3_offset;
const struct {
    void *alpha, *blend, *logic, *bias;
    arena_at (*take)(size_t, id<MTLBuffer> __unsafe_unretained *);
    _Atomic int *rounding, *override_half;
    int *half_rtz;
    _Atomic int *warnings;
} feo_m3_fragment = {
    &g_m3_alpha, &g_m3_blend, &g_m3_logic, &g_m3_offset, arena_sub_take,
    &g_rop_on, &g_rop_f16_ov, &g_rop_f16_hw_rtz, g_red_once
};
_Static_assert(sizeof(feo_m3_fragment) == 72 && sizeof(arena_at) == 24 && sizeof(p_poly_offset) == 12 &&
    offsetof(p_poly_offset, factor) == 0 && offsetof(p_poly_offset, units) == 4 && offsetof(p_poly_offset, clamp) == 8 &&
    MTLPixelFormatDepth16Unorm == 250 && NVN_ALPHA_FUNC_ALWAYS == 8 && NVN_LOGIC_OP_COPY == 3 &&
    offsetof(nvn_refl, color_mask) == 296 && offsetof(nvn_refl, color_known) == 297 &&
    offsetof(nvn_refl, omap) == 332 && offsetof(nvn_refl, omap_known) == 336, "Unexpected fragment state ABI");
extern int bz_on(void), rop_on(void), rop_f16_need(void);
extern uint32_t bz_word_for(const uint32_t *, const uint8_t *, uint32_t, const blend_st *);
extern uint32_t rop_word_for(const uint32_t *, const uint8_t *, uint32_t, const blend_st *, int);
static uint32_t bz_word(const uint8_t *lm) { return bz_word_for(g_pass.cfmt, lm, S.color.blend_en, S.blend); }
static uint32_t rop_word(const uint8_t *lm) { return rop_word_for(g_pass.cfmt, lm, S.color.blend_en, S.blend, lop_on()); }
extern uint64_t feo_m3_upload_alpha(uint64_t, uint32_t, float);
extern uint64_t feo_m3_upload_blend(uint64_t, uint32_t, uint32_t);
extern uint64_t feo_m3_upload_logic(uint64_t, uint32_t, const uint32_t *);
extern uint64_t feo_m3_upload_bias(uint64_t, const float *, uint32_t, uint32_t, const p_poly_offset *);
static void at_bind(id<MTLCommandEncoder> en) {
    uint64_t gpu = feo_m3_upload_alpha(g_pass.serial, S.color.alpha_func, S.alpha_ref);
    enc_r_args((id<MTL4RenderCommandEncoder>)en, MTLRenderStageFragment, gpu, DMSH_ALPHA_BUFFER);
}
static void lo_bind(id<MTLCommandEncoder> en) {
    uint64_t gpu = feo_m3_upload_logic(g_pass.serial, S.color.logic_op, g_pass.cfmt);
    enc_r_args((id<MTL4RenderCommandEncoder>)en, MTLRenderStageFragment, gpu, DMSH_LOGIC_BUFFER);
}
static void bc_bind(id<MTLCommandEncoder> en) {
    uint64_t gpu = feo_m3_upload_bias(g_pass.serial, S.has_vp ? S.dr : NULL, g_pass.dfmt, g_pass.nvn_dfmt, &S.po);
    enc_r_args((id<MTL4RenderCommandEncoder>)en, MTLRenderStageFragment, gpu, DMSH_BIAS_BUFFER);
}
#define g_bz_last g_m3_blend.words
static uint64_t g_bz_sgen;
static inline __attribute__((always_inline)) void bz_bind(__unsafe_unretained id<MTLCommandEncoder> en, const uint8_t *lm) {
    uint64_t gpu = g_m3_blend.gpu;
    if (__builtin_expect(pc_tp() != g_pc_rep_tp || lm || !gpu || g_m3_blend.pass != g_pass.serial || g_bz_sgen != g_mpso_sgen, 0)) {
        gpu = feo_m3_upload_blend(g_pass.serial, bz_word(lm), rop_word(lm));
        g_bz_sgen = lm ? 0 : g_mpso_sgen;
    }
    enc_r_args((id<MTL4RenderCommandEncoder>)en, MTLRenderStageFragment, gpu, DMSH_BLEND_BUFFER);
}
static int bc_sw_mode(void) { static int m = -1; if (m < 0) m = sw_mode("DM_NVN_BIAS_CLAMP", 1); return m; }
static uint64_t g_bc_draws, g_bc_skipped_fs, g_bc_loaded, g_bc_failed;
static id<MTLFunction> g_bc_fns[4];
static int g_bc_init;
const struct {
    void *functions;
    int *initialized;
    uint64_t *loaded, *failed;
} feo_m3_bias = {g_bc_fns, &g_bc_init, &g_bc_loaded, &g_bc_failed};
extern id<MTLFunction> bc_fs_fn(uint8_t);
extern id<MTLFunction> bc_vs_fn(NvShader *, int);
"#,
    )
}
