//! Metal archive files, discovery, index loading and compaction selection.
//! Keep ARC ownership of the plan and the renderer's VM and device calls.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static NSString *arch_keys_path(",
        "// g_arch_ix: DMPSOIX2",
        r#"extern NSString *arch_keys_path(NSString *);
extern int arch_keys_write(NSString *, NSData *, int);
extern NSData *arch_keys_read_ver(NSString *, int *, int *);
extern int arch_keys_old(NSString *);
extern NSUInteger feo_arch_index(nvn_hmap *, NSData *, id, int);
static NSData *arch_keys_read(NSString *path, int *complete) { return arch_keys_read_ver(path, complete, NULL); }
"#,
    )?;
    splice(
        src,
        "static void arch_compat_load(void) {",
        "static void arch_compat_note(",
        r#"extern NSMutableSet<NSString *> *feo_arch_lines(NSString *, NSString *);
extern void feo_arch_save(NSString *, NSString *, NSArray *);
static void arch_compat_load(void) {
    os_unfair_lock_lock(&g_arch_compat_lock);
    g_arch_compat_dir = g_arch_dir;
    g_arch_compat_set = feo_arch_lines(arch_compat_path(), arch_compat_head());
    g_arch_compat_dirty = 0;
    os_unfair_lock_unlock(&g_arch_compat_lock);
}
"#,
    )?;
    splice(
        src,
        "    if (dir) {\n        NSString *body = keys.count",
        "    pthread_mutex_unlock(&g_arch_compat_io_lock);",
        "    if (dir) feo_arch_save(dir, arch_compat_head(), keys);\n",
    )?;
    splice(
        src,
        "static void arch_reads_add(",
        "static NSError *arch_os_error(",
        r#"_Static_assert(sizeof(arch_reads) == 1040 && offsetof(arch_reads, kinds) == 1028 &&
    offsetof(arch_reads, bad_plat) == 1032 && ARCH_KIND_RENDER == 1 && ARCH_KIND_COMPUTE == 2,
    "Unexpected archive read plan ABI");
extern uint64_t arch_file_size(NSString *, arch_reads *);
extern void feo_arch_prefetch(NSString *, const arch_reads *);
"#,
    )?;
    splice(
        src,
        "// Metal's loader crashes on malformed containers",
        "static int arch_file_check(",
        "",
    )?;
    splice(
        src,
        "    int fd = open(path.fileSystemRepresentation, O_RDONLY);\n    if (fd >= 0) {\n        enum { CH =",
        "    id<MTL4Archive> a = [g_dev newArchiveWithURL:",
        "    feo_arch_prefetch(path, &rd);\n",
    )?;
    splice(
        src,
        "static ArchPlan *arch_plan(",
        "// Top-level mappings and reservations",
        r#"typedef struct {
    __unsafe_unretained NSString *bundle;
    NSArray *__unsafe_unretained parts, *__unsafe_unretained prewarm, *__unsafe_unretained run;
} feo_arch_plan_t;
typedef struct { uint64_t bytes, skipped_bytes; unsigned files, skipped; } feo_arch_budget_t;
_Static_assert(sizeof(feo_arch_plan_t) == 32 && sizeof(feo_arch_budget_t) == 24 && sizeof(feo_arch_batch_t) == 24, "Unexpected archive plan ABI");
extern feo_arch_plan_t feo_arch_plan(NSString *, NSString *, NSString *, int);
extern NSArray<NSString *> *feo_arch_adopt_names(NSString *, NSSet *, int);
extern int feo_arch_budget(NSString *, NSString *, feo_arch_plan_t, int, feo_arch_budget_t *);
static ArchPlan *arch_plan(NSString *device) {
    ArchPlan *p = [ArchPlan new];
    const char *e = getenv("DM_PSO_BUNDLE");
    if (e && *e && strcmp(e, "off")) {
        p->dir = @(e); p->gpu = [(id)g_dev respondsToSelector:@selector(architecture)] ? g_dev.architecture.name : nil;
    }
    feo_arch_plan_t plan = feo_arch_plan(p->dir, p->gpu, device, g_pre_tool);
    p->bundle = plan.bundle; p->parts = plan.parts; p->prewarm = plan.prewarm; p->run = plan.run;
    return p;
}
"#,
    )?;
    splice(
        src,
        "static int arch_admit(ArchPlan *plan,",
        "    uint64_t free, largest;",
        r#"static int arch_admit(ArchPlan *plan, NSString *device) {
    feo_arch_plan_t p = {plan->bundle, plan->parts, plan->prewarm, plan->run};
    feo_arch_budget_t b = {0};
    if (!feo_arch_budget(plan->dir, device, p, 0, &b)) return 0;
    uint64_t bytes = b.bytes, os_skipped_bytes = b.skipped_bytes;
    unsigned files = b.files, os_skipped = b.skipped;
"#,
    )?;
    splice(
        src,
        "static int arch_part_number(",
        "static NSUInteger arch_bundle_index(",
        "extern int arch_part_number(NSString *, NSString *, long *, long *);\n",
    )?;
    splice(
        src,
        "    const uint64_t *kv = keys.bytes; NSUInteger nk = keys.length / sizeof(uint64_t), added = 0;",
        "}\nstatic void pso_bundle_open(",
        "    return feo_arch_index(dst, keys, a, 0);\n",
    )?;
    splice(
        src,
        "            const uint64_t *kv = keys.bytes; nidx++;",
        "        } else [arch insertObject:a atIndex:nplain++];",
        "            nidx++;\n            nkeys += feo_arch_index(&g_arch_ix, keys, a, 0);\n",
    )?;
    splice(
        src,
        "                NSData *keys = ix[0]; const uint64_t *kv",
        "                if ([ix[1] intValue]) [ixf addObject:a];",
        "                nkeys += feo_arch_index(&g_arch_ix, ix[0], a, 0);\n",
    )?;
    splice(
        src,
        "static int arch_tier(",
        "static int arch_compact_takes(",
        r#"typedef struct { int top, low; unsigned char *state; } feo_arch_pick_t;
_Static_assert(PSO_ARCH_COMPACT == 8 && sizeof(feo_arch_pick_t) == 16, "Unexpected compaction ABI");
extern int feo_arch_tier(NSString *, int);
extern void feo_arch_low_drop(NSString *, NSSet *);
extern feo_arch_pick_t feo_arch_pick(NSArray *, NSString *, int, int, int (*)(void));
static inline __attribute__((unused)) int arch_tier(NSString *p) { return feo_arch_tier(p, g_arch_period_max); }
static NSString *arch_compact_low_path(void) { return g_arch_dir ? [g_arch_dir stringByAppendingPathComponent:@"compact_low.tsv"] : nil; }
static inline __attribute__((unused)) NSSet<NSString *> *arch_compact_low_load(void) { return feo_arch_lines(arch_compact_low_path(), nil); }
static void arch_compact_low_save(NSArray<NSString *> *names) { feo_arch_save(arch_compact_low_path(), nil, names); }
static void arch_compact_low_drop(NSSet<NSString *> *drop) { feo_arch_low_drop(arch_compact_low_path(), drop); }
static void arch_compact_pick(NSArray<NSString *> *paths) {
    feo_arch_pick_t pick = feo_arch_pick(paths, arch_compact_low_path(), g_arch_period_max, g_pre_tool, arch_compact_allowed);
    if (!pick.state) return;
    g_compact_state = pick.state;
    g_compact_files = paths; g_compact_enabled = 1;
    if (pick.low) MLOG("pipeline archive: compacting %d low-use files on this start%s", pick.low, pick.top >= 0 ? " (with tier compaction)" : "");
}
"#,
    )?;
    splice(
        src,
        "    NSArray<NSString *> *all = [NSFileManager.defaultManager contentsOfDirectoryAtPath:g_arch_dir error:nil];\n    NSMutableArray<NSString *> *names = [NSMutableArray array];",
        "    uint64_t free_va = 0, largest = 0;",
        r#"    NSArray<NSString *> *names = feo_arch_adopt_names(g_arch_dir, g_arch_opened, prebuilt_only);
    if (!names.count) return;
    feo_arch_budget_t b = {0};
    if (!feo_arch_budget(nil, g_arch_dir, (feo_arch_plan_t){.run = names}, 1, &b) || !b.files) return;
    uint64_t bytes = b.bytes;
    unsigned files = b.files;
"#,
    )?;
    splice(
        src,
        "        NSData *keys = ix[0]; const uint64_t *kv",
        "        if ([ix[1] intValue]) [ixf addObject:a];",
        "        nkeys += feo_arch_index(&g_arch_ix, ix[0], a, 1);\n",
    )?;
    splice(
        src,
        "static id<MTL4Archive> arch_index_find_ex(",
        "static id<MTL4Archive> arch_index_find(",
        r#"typedef uint64_t (*feo_arch_key_fn)(MTL4PipelineDescriptor *);
extern id<MTL4Archive> feo_arch_find(MTL4PipelineDescriptor *, const nvn_hmap *, const nvn_hmap *,
    uint64_t *, uint64_t *, feo_arch_key_fn, feo_arch_key_fn, int (*)(id<MTL4Archive>));
static int feo_arch_usable(id<MTL4Archive> a) {
    ArchCompat *c = objc_getAssociatedObject(a, &g_arch_compat_tag);
    return !c || atomic_load_explicit(&c->state, memory_order_acquire) >= 0;
}
static id<MTL4Archive> arch_index_find_ex(MTL4PipelineDescriptor *d, uint64_t *k2_out, uint64_t *k3_out) {
    return feo_arch_find(d, &g_arch_ix, &g_arch_ix3, k2_out, k3_out, arch_key, arch_key3, feo_arch_usable);
}
"#,
    )?;
    splice(
        src,
        "    NSMutableArray *opened = [NSMutableArray arrayWithCapacity:np], *ixs =",
        "    NSMutableArray<id<MTL4Archive>> *all = [NSMutableArray arrayWithCapacity:np];",
        r#"    feo_arch_batch_t batch = feo_arch_batch(nil, paths, FEO_ARCH_PARTS, arch_open);
    NSArray *opened = batch.archives, *ixs = batch.indexes, *errs = batch.errors;
"#,
    )?;
    splice(
        src,
        "    NSMutableArray *opened = [NSMutableArray arrayWithCapacity:nn], *ixs =",
        "    for (NSUInteger i = 0; i < nn; i++) {\n        NSString *name = names[i],",
        r#"    feo_arch_batch_t batch = feo_arch_batch(dir, names, FEO_ARCH_PREWARM, arch_open);
    NSArray *opened = batch.archives, *ixs = batch.indexes, *why = batch.errors;
"#,
    )?;
    splice(
        src,
        "            NSUInteger nn = names.count; NSMutableArray *opened =",
        "            NSMutableArray<id<MTL4Archive>> *ixf = [NSMutableArray array]",
        r#"            NSUInteger nn = names.count;
            feo_arch_batch_t batch = feo_arch_batch(g_arch_dir, names, FEO_ARCH_RUN, arch_open);
            NSArray *opened = batch.archives, *ixs = batch.indexes, *why = batch.errors;
"#,
    )?;
    splice(
        src,
        "    NSMutableArray *opened = [NSMutableArray arrayWithCapacity:nn], *ixs =",
        "    NSMutableArray<id<MTL4Archive>> *ixf = [NSMutableArray arrayWithArray:g_arch_ixf",
        r#"    arch_map_install();
    feo_arch_batch_t batch = feo_arch_batch(g_arch_dir, names, FEO_ARCH_RUN, arch_open);
    NSArray *opened = batch.archives, *ixs = batch.indexes, *why = batch.errors;
"#,
    )?;
    splice(
        src,
        "@implementation ArchPlan @end",
        "typedef struct {\n    __unsafe_unretained NSString *bundle;",
        r#"@implementation ArchPlan @end
enum { FEO_ARCH_RUN, FEO_ARCH_PARTS, FEO_ARCH_PREWARM };
typedef struct { NSArray *__unsafe_unretained archives, *__unsafe_unretained indexes, *__unsafe_unretained errors; } feo_arch_batch_t;
extern feo_arch_batch_t feo_arch_batch(NSString *, NSArray *, int, id<MTL4Archive> (*)(NSString *, NSError **));
"#,
    )
}
