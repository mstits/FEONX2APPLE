// SPDX-License-Identifier: MIT
//! The renderer owns the shared globals and shader objects. Pass their
//! addresses to Rust so teardown, tests and worker threads see the same state.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "typedef struct {\n    size_t next, added;\n    const char *name;",
        "static feo_shmap_table g_shmap_store;",
        r#"_Static_assert(sizeof(shmap_tbl_ent) == 16 && offsetof(shmap_tbl_ent, key_off) == 8 &&
    offsetof(shmap_tbl_ent, lib_idx) == 13 && sizeof(feo_shmap_table) == 48 &&
    offsetof(feo_shmap_table, arena) == 24 && !__builtin_strcmp(DMSH_KIND_GEOMETRY, "geometry"),
    "Unexpected shader index ABI");
extern const shmap_tbl_ent *feo_shmap_find(const feo_shmap_table *, const char *, size_t);
"#,
    )?;
    splice(
        src,
        "static NSString *shmap_stage_str(",
        "@interface MslSibLib",
        r#"static const shmap_tbl_ent *shmap_tbl_find_bytes(const char *key, size_t klen) {
    return feo_shmap_find(&g_shmap_store, key, klen);
}
"#,
    )?;
    splice(
        src,
        "static NSString *msl_base_key(",
        "static NSString *msl_dir_at(",
        r#"typedef struct { void *table, *stages, *owner, *libraries, *upscale, *siblings; } feo_shader_index;
static const feo_shader_index feo_m3_shader_index = { &g_shmap_store, &g_shmap, &g_shmap_tbl_owner, &g_shlib, &g_up_keys, &g_sib_libs };
extern NSString *feo_m3_stage(const feo_shader_index *, NSString *);
extern uint8_t feo_m3_library(const feo_shader_index *, NSString *);
extern NSUInteger feo_m3_index(const feo_shader_index *, const char *, size_t, uint8_t);
static NSString *shmap_stage_only(NSString *key) { return feo_m3_stage(&feo_m3_shader_index, key); }
static uint8_t msl_lib_index(NSString *pc) { return feo_m3_library(&feo_m3_shader_index, pc); }
"#,
    )?;
    splice(
        src,
        "static NSUInteger shmap_parse_bytes(",
        "static NSUInteger shmap_parse_lines(",
        r#"static NSUInteger shmap_parse_bytes(const char *buf, size_t len, uint8_t lib_idx) {
    return feo_m3_index(&feo_m3_shader_index, buf, len, lib_idx);
}
"#,
    )?;
    splice(
        src,
        "// A bank with room for `room`",
        "typedef struct {\n    uint64_t hash;\n    __unsafe_unretained id<MTLBuffer> buf;",
        "// Shader constant bank entries retain a borrowed buffer identity.\n",
    )?;
    splice(
        src,
        "extern int feo_c1_zero(",
        "static inline void c1_ensure(",
        r#"_Static_assert(C1_BANK_SIZE == (4u << 20) && C1_DECL_SIZE == (64u << 10) &&
    MTLResourceStorageModeShared == 0, "Unexpected constant buffer layout");
typedef struct {
    void *cache, *banks;
    size_t *offset, *allocated, *used;
    uint64_t *count;
    void (*resident)(id<MTLBuffer>);
} feo_constant_banks;
static void feo_c1_resident(id<MTLBuffer> b) { res_add(b); }
static const feo_constant_banks feo_banks = {
    &g_c1_cache, &g_c1_banks, &g_c1_bank_off, &g_c1_alloc_bytes, &g_c1_data_bytes, &g_c1_count, feo_c1_resident
};
extern int feo_m3_constants(const feo_constant_banks *, id, const uint8_t *, size_t, const char *, int, NSSet *,
                            id<MTLBuffer> __strong *, uint64_t *, size_t *);
static void c1_store(NvShader *o) {
    os_unfair_lock_lock(&g_c1_lock);
    if (!o->c1buf && !o->c1_zero) {
        MslSibLib *sib = o->msl_lib && o->msl_lib <= g_sib_libs.count ? g_sib_libs[o->msl_lib - 1] : nil;
        int dedicated = o->geo_vertices || !(sib ? sib->c1_full_valid : g_c1_full_valid);
        int result = feo_m3_constants(&feo_banks, g_dev, o->rf.c1, o->rf.c1_len, o->key, dedicated,
                                     sib ? sib->c1_full : g_c1_full, &o->c1buf, &o->c1_gpu, &o->c1off);
        if (result < 0) { os_unfair_lock_unlock(&g_c1_lock); MDIE("c1 buffer block allocation failed"); }
        o->c1_zero = !result;
        free(o->rf.c1); o->rf.c1 = NULL;
    }
    os_unfair_lock_unlock(&g_c1_lock);
}
"#,
    )?;
    splice(
        src,
        "// The library may be one file beside its folder",
        "static NSString *exe_rel(",
        r#"// Metal library sources. Keep ARC ownership and the libdispatch block
// boundary in the renderer. The slot lock and atomics are shared with Rust.
static int arch_vm_room(uint64_t *free, uint64_t *largest);
_Static_assert(sizeof(msl_img_slot_t) == 96 && offsetof(msl_img_slot_t, lock) == 8 &&
    offsetof(msl_img_slot_t, whole_state) == 72 && offsetof(msl_img_slot_t, base) == 80 &&
    offsetof(msl_img_slot_t, len) == 88 && MSL_MAX_LIBS == 16 && sizeof(msl_map) == 32 &&
    offsetof(romfs_img, fd) == 0 && offsetof(img_ent, b) == 8 && CC_SHA256_DIGEST_LENGTH == 32 &&
    OBJC_ASSOCIATION_COPY_NONATOMIC == 3, "Unexpected Metal library ABI");
typedef struct {
    void *directory, *siblings, *device, *data;
    msl_img_slot_t *slots;
    _Atomic int *copy;
    _Atomic uint64_t *loaded, *bytes, *failed, *failed_bytes;
    const void *tag, *sha, *file;
    NSString *(*sibling)(MslSibLib *, int *);
    romfs_img *(*open)(const char *);
    void (*close)(romfs_img *);
    const img_ent *(*find)(const romfs_img *, const char *);
    int (*map)(const romfs_img *, const img_ent *, msl_map *);
    int (*read)(int, void *, size_t, off_t);
    int (*room)(uint64_t *, uint64_t *);
    int64_t (*size)(int);
    void *(*mapping)(void *, size_t, int, int, int, off_t);
    int (*unmap)(void *, size_t);
    void *(*payload)(msl_map, int);
    void *(*subrange)(dispatch_data_t, size_t, size_t);
    NSData *(*trailer_data)(NSString *);
    int (*trailer_map)(NSString *, msl_map *, int *);
    NSString *(*live)(NSString *);
    id<MTLLibrary> (*compile)(NSString *, NSError **);
    void (*log)(const char *, ...);
} feo_m3_loader;
static const feo_m3_loader feo_msl;
extern const img_ent *feo_m3_image(const feo_m3_loader *, NSString *, romfs_img **);
extern void feo_m3_reset_images(const feo_m3_loader *);
extern NSData *feo_m3_data(const feo_m3_loader *, NSString *);
static const img_ent *msl_image_file(NSString *path, romfs_img **img) { return feo_m3_image(&feo_msl, path, img); }
static void msl_image_reset(void) { feo_m3_reset_images(&feo_msl); }
static NSData *msl_data(NSString *path) { return feo_m3_data(&feo_msl, path); }
"#,
    )?;
    splice(
        src,
        "static id<MTLLibrary> lib_tag_bytes(",
        "// NVN depth mode (nvnDeviceSetDepthMode)",
        r#"static _Atomic int g_lib_copy_mode = -1;
static NSString *feo_m3_sibling(MslSibLib *s, int *slot) { *slot = s->slot_idx; return s->msl_dir; }
static int64_t feo_m3_size(int fd) { struct stat st; return fstat(fd, &st) ? -1 : st.st_size; }
static void *feo_m3_subrange(dispatch_data_t data, size_t off, size_t len) {
    return (__bridge_retained void *)dispatch_data_create_subrange(data, off, len);
}
static void *feo_m3_payload(msl_map m, int borrow) {
    if (!borrow) return (__bridge_retained void *)dispatch_data_create(m.data, m.size, NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
    return (__bridge_retained void *)dispatch_data_create(m.data, m.size, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0),
        ^{ munmap(m.base, m.base_len); });
}
static id<MTLLibrary> feo_m3_compile(NSString *source, NSError **err) {
    MTLCompileOptions *options = [MTLCompileOptions new];
    options.languageVersion = MTLLanguageVersion4_0;
    options.preserveInvariance = YES;
    options.mathMode = MTLMathModeRelaxed;
    plain_compile_begin();
    NSError *error = nil;
    id<MTLLibrary> lib = [g_dev newLibraryWithSource:source options:options error:&error];
    return lib_tag(compile_done(lib, error, err), lib_digest(source.UTF8String, [source lengthOfBytesUsingEncoding:NSUTF8StringEncoding]));
}
static const feo_m3_loader feo_msl = {
    &g_msl_dir, &g_sib_libs, &g_dev, g_msl_slot_data, g_msl_slots, &g_lib_copy_mode,
    &g_lib_data_n, &g_lib_data_bytes, &g_lib_data_fails, &g_lib_data_fail_bytes,
    &g_lib_tag, &g_lib_sha256, &g_lib_file, feo_m3_sibling, romfs_image_open, romfs_image_close,
    msl_image_find, msl_image_map, romfs_image_read, arch_vm_room, feo_m3_size, mmap, munmap,
    feo_m3_payload, feo_m3_subrange,
    msl_trailer_data, msl_trailer_lib_map, live_artifact, feo_m3_compile, dm_log
};
extern int feo_m3_copy_mode(const feo_m3_loader *);
extern id<MTLLibrary> feo_m3_mark(const feo_m3_loader *, id<MTLLibrary>, NSString *);
extern id<MTLLibrary> feo_m3_load(const feo_m3_loader *, NSString *, NSError **);
static int lib_copy_mode(void) { return feo_m3_copy_mode(&feo_msl); }
static int lib_copy_forced(void) { return lib_copy_mode() == 1; }
static int lib_borrow(void) { return !lib_copy_forced(); }
static id<MTLLibrary> lib_mark_file(id<MTLLibrary> lib, NSString *path) { return feo_m3_mark(&feo_msl, lib, path); }
static id<MTLLibrary> lib_from_file(NSString *path, NSError **err) { return feo_m3_load(&feo_msl, path, err); }
"#,
    )?;
    splice(
        src,
        "static NSString *exe_rel(",
        "// Shader mapping table (output of tools/shader_map.py)",
        "",
    )?;
    splice(
        src,
        "static void shmap_add_sibling_cb(",
        "typedef struct {\n    uint64_t sbufu_addr",
        r#"typedef struct {
    const feo_shader_index *index;
    const feo_m3_loader *loader;
    void *path;
    const size_t *count;
    int (*missing)(void);
    int (*column)(const char *, const char *, char *, size_t);
    void (*programs)(void);
    void (*register_sibling)(int, uint8_t, NSString *, NSString *);
    void (*primary)(NSString *, NSString *, NSString *);
} feo_m3_routes;
static void feo_m3_register(int program, uint8_t slot, NSString *path, NSString *dir) {
    MslSibLib *s = [MslSibLib new];
    s->program = program;
    s->slot_idx = slot;
    s->shmap_path = path;
    s->msl_dir = dir;
    [g_sib_libs addObject:s];
}
static void feo_m3_primary(NSString *path, NSString *dir, NSString *game) {
    shmap_load_tables(path, dir, game, 0, &g_c1_full_valid, &g_c1_full, &g_cb_ext);
}
extern void feo_m3_add_sibling(const feo_m3_routes *, int, const char *, int, const char *);
extern void feo_m3_routes_read(const feo_m3_routes *, const char *, const char *);
static void shmap_add_sibling_cb(int, const char *, void *);
static void feo_m3_each_program(void) { dm_programs_each(shmap_add_sibling_cb, NULL); }
static const feo_m3_routes feo_routes = {
    &feo_m3_shader_index, &feo_msl, &g_shmap_path, &g_shmap_tbl_n, msl_trailer_log_missing,
    dm_programs_row_get, feo_m3_each_program, feo_m3_register, feo_m3_primary
};
static void shmap_add_sibling_cb(int program, const char *row, __unused void *ctx) {
    feo_m3_add_sibling(&feo_routes, DM_GAME_PROGRAM_ID & 0xfff, DMSH_CHAIN, program, row);
}
static void shmap_read(void) {
    if (!g_shmap) feo_m3_routes_read(&feo_routes, DM_GAME_ID, DMSH_CHAIN);
}

"#,
    )?;
    splice(
        src,
        "@implementation NvShader\n- (instancetype)init {",
        "- (instancetype)initCompact {",
        r#"_Static_assert(NVN_REFL_MAXB == 255 && DMSH_GPTR_MAX == 64 && sizeof(nvn_refl) == 408 &&
    sizeof(nvn_rbind) == 28 && sizeof(struct nvn_refl_bf) == 936, "Unexpected shader reflection ABI");
extern void feo_m3_shader_init(nvn_refl *);
extern NSUInteger feo_m3_shader_arguments(const nvn_refl *);
@implementation NvShader
- (instancetype)init {
    if ((self = [super init])) feo_m3_shader_init(&rf);
    return self;
}
"#,
    )?;
    splice(
        src,
        "    int max_aid = -1;\n    for (int i = 0; i < sh->rf.nb;",
        "    return sh->arg_len;\n}",
        "    sh->arg_len = feo_m3_shader_arguments(&sh->rf);\n",
    )?;
    splice(
        src,
        "static FILE *pso_record_file(void) {",
        "static void pso_record(const char *fmt, ...) {",
        r#"extern FILE *feo_m3_record_file(FILE **, int *);
static FILE *pso_record_file(void) { return feo_m3_record_file(&g_pso_record, &g_pso_record_checked); }
"#,
    )?;
    splice(
        src,
        "void mtl_device_reset_depth(void) {",
        "// The Metal 4 function descriptor of each function",
        r#"extern void feo_m3_depth(_Atomic int *, _Atomic int *, _Atomic uint32_t *, int, void (*)(const char *, ...));
void mtl_device_reset_depth(void) {
    feo_m3_depth(&g_depth_zero, &g_vs_loaded, &g_depth_dev_gen, 0, dm_log);
}
void mtl_set_depth_zero(int on) {
    feo_m3_depth(&g_depth_zero, &g_vs_loaded, NULL, on, dm_log);
}
"#,
    )?;
    Ok(())
}
