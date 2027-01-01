//! Bind the live PSO compiler, its atomic counters and the replay locks to
//! the Rust export, startup cache, and fallback resource implementations.
use super::splice;
use anyhow::Result;

const EXPORT: &str = r#"id feo_m5_library(id lib, int path) {
    return objc_getAssociatedObject(lib, path ? &g_lib_file : &g_lib_sha256);
}
id feo_m5_constants(MTLFunctionConstantValues *cv) { return fc_lookup(cv); }
id feo_m5_digest(NSData *data) { return lib_digest(data.bytes, data.length); }
uint64_t feo_m5_archive_key(MTL4PipelineDescriptor *d, int fallback) {
    MTL4PipelineDescriptor *desc = fallback ? mtl4_desc_sparse_off_false(d) : d;
    return desc ? arch_key(desc) : 0;
}
"#;

const WRITE: &str = r#"id feo_m5_descriptors(WarmTask *task) NS_RETURNS_RETAINED { return pre_export_task(task); }
void feo_m5_loaded(void) { g_warm_dict = nil; g_warm_loads = nil; }
extern int feo_m5_export(id, int, long, id, id, id, uint64_t);
static int pre_export_lists(NSArray<NSString *> *paths, int threads, NSString *out_dir) {
    uint64_t start = bp_now();
    warm_load_begin();
    long lines = 0;
    NSArray *tasks = warm_parse(paths, &lines);
    MLOG("pipeline prebuild: exporting %ld prewarm lines of %s in %lu tasks, %d workers", lines, [paths componentsJoinedByString:@" and "].UTF8String, (unsigned long)tasks.count, threads);
    return feo_m5_export(tasks, threads, lines, @(DMSH_CHAIN), atomic_load(&g_depth_zero) ? @"near=0" : @"near=-w", out_dir, start);
}
int feo_m5_write(NSDictionary *doc, NSString *out_dir, long lines, const NSUInteger *totals, uint64_t start) {
    NSFileManager *fm = NSFileManager.defaultManager;
    if (![fm createDirectoryAtPath:out_dir withIntermediateDirectories:YES attributes:nil error:nil]) {
        MLOG("[RED] pipeline prebuild: cannot create %s", out_dir.UTF8String); return 2;
    }
    NSString *depth = doc[@"depth"];
    NSUInteger count = [doc[@"pipelines"] count];
"#;

const CACHE: &str = r#"typedef struct {
    uint8_t env[32], file[32];
    uint32_t lines, render, compute, mesh, fz, stale, hits;
    __unsafe_unretained NSData *keys, *text;
} feo_m5_record;
_Static_assert(sizeof(feo_m5_record) == 112 && sizeof(warm_key_pair_t) == 16, "Warm record ABI");
void feo_m5_read_record(WarmKeyRec *r, feo_m5_record *v) {
    memcpy(v->env, r->env_hash, 32); memcpy(v->file, r->file_hash, 32);
    v->lines = r->lines; v->render = r->rps; v->compute = r->cps; v->mesh = r->mps;
    v->fz = r->skip_fz; v->stale = r->skip_stale; v->hits = r->arch_hits;
    v->keys = r->keys; v->text = r->non_arch_text;
}
WarmKeyRec *feo_m5_save_record(const feo_m5_record *v) {
    WarmKeyRec *r = [WarmKeyRec new];
    memcpy(r->env_hash, v->env, 32); memcpy(r->file_hash, v->file, 32);
    r->lines = v->lines; r->rps = v->render; r->cps = v->compute; r->mps = v->mesh;
    r->skip_fz = v->fz; r->skip_stale = v->stale; r->arch_hits = v->hits;
    r->keys = v->keys; r->n_keys = (uint32_t)(r->keys.length / sizeof(warm_key_pair_t));
    r->non_arch_text = v->text; r->non_arch_bytes = (uint32_t)r->non_arch_text.length;
    return r;
}
typedef struct {
    _Atomic uint64_t *rps, *cps, *mps, *fz, *stale, *hits;
    _Atomic long *done;
    _Atomic int *stop, *capped, *budget, *failed;
    warm_prog_t *progress;
    __typeof__(&warm_keys_load) load;
    __typeof__(&warm_keys_verify_hit) verify;
    __typeof__(&warm_keys_save) save;
    __typeof__(&warm_keys_rec_hash) hash;
    __typeof__(&warm_seen_new) seen;
    __typeof__(&warm_parse_datas_ex) parse;
    __typeof__(&warm_parse_datas) cached;
    __typeof__(&warm_parse_cap) parse_paths;
    __typeof__(&warm_prepare) prepare;
    __typeof__(&warm_prog_begin) begin;
    __typeof__(&warm_prepare_run) run;
    __typeof__(&warm_prog_end) end;
    void (*batch_begin)(void), (*batch_end)(void), (*record_begin)(void);
    __typeof__(&warm_rec_finish) record_end;
    void (*finish)(void), (*prebuild)(void);
    int (*workers)(void);
} feo_m5_control;
_Static_assert(sizeof(feo_m5_control) == 31 * sizeof(void *), "Warm cache ABI");
extern void feo_m5_prepare_cache(const feo_m5_control *, id, id, long, int, const uint8_t *, uint64_t);
"#;
const PREPARE: &str = r#"        warm_prog_t progress;
        const feo_m5_control api = {
            &g_warm_rps, &g_warm_cps, &g_warm_mps, &g_warm_skip_fz, &g_warm_skip_stale, &g_warm_arch_hits,
            &g_warm_done, &g_warm_stop, &g_warm_capped, &g_warm_budget_stop, &g_pre_warm_failed, &progress,
            warm_keys_load, warm_keys_verify_hit, warm_keys_save, warm_keys_rec_hash, warm_seen_new,
            warm_parse_datas_ex, warm_parse_datas, warm_parse_cap, warm_prepare, warm_prog_begin,
            warm_prepare_run, warm_prog_end, arch_batch_begin, arch_batch_end, warm_rec_begin,
            warm_rec_finish, warm_finish, prepare_prebuild, prepare_workers
        };
        feo_m5_prepare_cache(&api, paths, user_path, cap, skipped_community, use_kcache ? env_hash : NULL, prep_t0);
        return;
    }
"#;

const RESOURCES: &str = r#"_Static_assert(sizeof(ds_st) == 8 && DMY_NT == 10 && NVN_DPF_UINT == 1 && NVN_DPF_SINT == 2 && NVN_DPF_DEPTH == 3 &&
    MTLTextureType2DMultisample == 4 && MTLTextureType2DMultisampleArray == 8 && MTLTextureTypeTextureBuffer == 9 &&
    MTLTextureTypeCube == 5 && MTLTextureTypeCubeArray == 6 && MTLPixelFormatDepth32Float == 252 &&
    MTLPixelFormatRGBA16Uint == 113 && MTLPixelFormatRGBA16Sint == 114 && MTLPixelFormatRGBA16Float == 115 &&
    MTLPixelFormatRGBA32Uint == 123 && MTLPixelFormatRGBA32Sint == 124 && MTLPixelFormatRGBA32Float == 125 &&
    MTLPixelFormatRGBA8Unorm == 70 && MTLResourceStorageModePrivate == 32 && MTLResourceCPUCacheModeWriteCombined == 1 &&
    sizeof(MTLTextureSwizzleChannels) == 4 && sizeof(MTLRegion) == 48 && sizeof(MTLClearColor) == 32, "Metal binding ABI");
extern id feo_m5_depth(id, nvn_hmap *, ds_st, const uint32_t *, const uint32_t *, int, int);
extern id feo_m5_dummy(id, int, NSUInteger, int, uint64_t *, __strong id *);
extern id feo_m5_zero_sampler(id);
extern uint32_t feo_m5_lead(int, id);
static __strong id g_dummy_tex_cache[DMY_NT][4], g_dummy_img_cache[DMY_NT][4], g_dummy_tbuf_cache[4];
static id g_tbs_blk, g_tbs_views;
static size_t g_tbs_off;
static uint64_t g_tbs_copies;
static struct { __unsafe_unretained id src, copy; uint64_t epoch, rid; } g_tbs_cache[512];
typedef struct {
    __strong id *block, *views;
    size_t *used;
    uint64_t *copies;
    void *cache;
} feo_m5_stage;
extern id feo_m5_shadow(id, uint64_t, int, id, uint64_t *, feo_m5_stage *);
static id<MTLDepthStencilState> dss_get(int hd, int hs) {
    return feo_m5_depth(g_dev, &g_dss, S.ds, S.st_vmask, S.st_wmask, hd, hs);
}
static id<MTLBuffer> dummy_buf(void);
static uint64_t g_dummy_img_rid[DMY_NT][4], g_dummy_tbuf_rid[4];
static id<MTLTexture> dummy_tex(int tt, int pf) {
    return feo_m5_dummy(g_dev, 0, tt, pf, &g_dummy_tex_rid[tt % DMY_NT][pf & 3], &g_dummy_tex_cache[tt % DMY_NT][pf & 3]);
}
static id<MTLTexture> dummy_img(int tt, int pf) {
    return feo_m5_dummy(g_dev, 1, tt, pf, &g_dummy_img_rid[tt % DMY_NT][pf & 3], &g_dummy_img_cache[tt % DMY_NT][pf & 3]);
}
static id<MTLTexture> dummy_tbuf(int pf) { return feo_m5_dummy(g_dev, 2, 9, pf, &g_dummy_tbuf_rid[pf & 3], &g_dummy_tbuf_cache[pf & 3]); }
static id<MTLSamplerState> dummy_samp(void) { return feo_m5_zero_sampler(g_dev); }
static uint32_t tbuf_lead(int tid, id<MTLTexture> t) { return feo_m5_lead(tid, t); }
static id<MTLTexture> tbuf_shadow(int tid, id<MTLTexture> t, uint64_t *rid) {
    feo_m5_stage stage = {&g_tbs_blk, &g_tbs_views, &g_tbs_off, &g_tbs_copies, g_tbs_cache};
    return feo_m5_shadow(g_dev, g_fence + 1, tid, t, rid, &stage);
}
void feo_m5_resident(id<MTLAllocation> obj) { res_add(obj); }
void feo_m5_defer(id obj) { defer_obj_release(obj); }
id feo_m5_command(void) { return cl_cb(); }
id feo_m5_zero_buffer(void) { return dummy_buf(); }
id feo_m5_registered(int tid, uint32_t *width) {
    if (tid < 0 || tid >= g_ntreg || !g_treg[tid].ok || g_treg[tid].t.d.target != NVN_TEXTURE_TARGET_BUFFER) return nil;
    void *view = NULL;
    tex_fast_rid(tid, &view);
    *width = g_treg[tid].t.d.width;
    return (__bridge id)view;
}
int feo_m5_block_bytes(int tid) {
    int bw, bh;
    return nvn_fmt_bpb(g_treg[tid].t.d.format, &bw, &bh);
}
void feo_m5_resource_notice(int event, size_t off, size_t w, size_t pf, size_t n) {
    if (event == 139) RED_ONCE(139, "cannot create the zero multisample texture (type %lu, Metal format %lu)", w, pf);
    else if (event == 117) RED_ONCE(117, "buffer texture at pool offset %#lx (below Metal's view alignment) in a pool the CPU cannot access, read through a binding with no offset table entry: read %u elements early", off, (unsigned)w);
    else if (event == 118) RED_ONCE(118, "no staging block for buffer textures below Metal's view alignment");
    else if (event == 119) RED_ONCE(118, "cannot copy a buffer texture below Metal's view alignment (%lu elements, format %lu)", w, pf);
    else MLOG("buffer texture at pool offset %#lx (below Metal's view alignment) read through an aligned copy, its binding having no offset table entry: %lu elements, format %lu, %zu bytes (first case)", off, w, pf, n);
}
"#;

const INDICES: &str = r#"extern id feo_m5_indices(id, uint32_t, int, uint64_t *) NS_RETURNS_RETAINED;
static void quad_ib_make(void) {
    if (!g_quad_ib) g_quad_ib = feo_m5_indices(g_dev, SHARED_IB_N, 0, &g_quad_gpu);
}
static void fan_ib_make(void) {
    if (!g_fan_ib) g_fan_ib = feo_m5_indices(g_dev, SHARED_IB_N, 1, &g_fan_gpu);
}
"#;
pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "@interface Mtl4Export : NSObject",
        "// Metal 4 descriptor projection",
        EXPORT,
    )?;
    splice(
        src,
        "extern void *feo_late_export(",
        "static NSArray<MTL4PipelineDescriptor *> *pre_export_task(",
        "",
    )?;
    splice(
        src,
        "static int pre_export_lists(",
        "    NSError *je = nil; NSData *jdata",
        WRITE,
    )?;
    splice(
        src,
        "    NSString *stamp = [NSString stringWithFormat:@\"chain\\t%s\\ndepth\\t%s\\nlines\\t%ld\\npipelines",
        "// DM_PSO_PREBUILD=tool:",
        r#"    NSString *stamp = [NSString stringWithFormat:@"chain\t%s\ndepth\t%s\nlines\t%ld\npipelines\t%lu\n%@", DMSH_CHAIN, depth.UTF8String, lines, count, arch_os_build()];
    [stamp writeToFile:[out_dir stringByAppendingPathComponent:@"prewarm.tsv"] atomically:YES encoding:NSUTF8StringEncoding error:nil];
    MLOG("pipeline prebuild: exported %lu unique pipelines from %ld prewarm lines in %.1f s (%lu render, %lu mesh, %lu compute, %lu skipped)",
        count, lines, (bp_now() - start) / 1e9, totals[0], totals[1], totals[2], totals[3]);
    return count ? 1 : 2;
}
"#,
    )?;
    splice(
        src,
        "@interface WarmScanFile : NSObject",
        "static void warm_start(void) {",
        CACHE,
    )?;
    splice(
        src,
        "        NSMutableArray<WarmKeyRec *> *kept_recs",
        "    dispatch_queue_attr_t attr = dispatch_queue_attr_make_with_qos_class(DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INITIATED, 0);   // Not optional",
        PREPARE,
    )?;
    splice(
        src,
        "static id<MTLDepthStencilState> dss_get(int has_depth, int has_stencil) {",
        "static uint64_t dummy_samp_rid(void) {",
        RESOURCES,
    )?;
    splice(
        src,
        "static void quad_ib_make(void) {",
        "static id<MTL4RenderCommandEncoder> rp_begin(void);",
        INDICES,
    )
}
