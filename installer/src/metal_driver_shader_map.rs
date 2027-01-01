//! Keep Foundation collection updates on the Objective-C side. Known rows
//! normally stay in Rust from line splitting through insertion.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static shmap_tbl_ent *g_shmap_tbl;",
        "static NSString *shmap_stage_str(",
        r#"typedef struct {
    shmap_tbl_ent *entries;
    size_t capacity, count;
    char *arena;
    size_t used, reserved;
} feo_shmap_table;
typedef struct {
    size_t next, added;
    const char *name;
    size_t name_len;
    const char *stage;
    size_t stage_len;
    uint8_t id, deferred, upscale;
} feo_shmap_cursor;
_Static_assert(sizeof(shmap_tbl_ent) == 16 && offsetof(shmap_tbl_ent, key_off) == 8 &&
    offsetof(shmap_tbl_ent, lib_idx) == 13 && sizeof(feo_shmap_table) == 48 &&
    offsetof(feo_shmap_table, arena) == 24 && sizeof(feo_shmap_cursor) == 56 &&
    offsetof(feo_shmap_cursor, upscale) == 50 && !__builtin_strcmp(DMSH_KIND_GEOMETRY, "geometry"),
    "Unexpected shader index ABI");
extern int feo_shmap_parse(feo_shmap_table *, const char *, size_t, uint8_t, int, feo_shmap_cursor *);
extern int feo_shmap_insert(feo_shmap_table *, const feo_shmap_cursor *, uint8_t);
extern const shmap_tbl_ent *feo_shmap_find(const feo_shmap_table *, const char *, size_t);
static feo_shmap_table g_shmap_store;
#define g_shmap_tbl g_shmap_store.entries
#define g_shmap_tbl_cap g_shmap_store.capacity
#define g_shmap_tbl_n g_shmap_store.count
#define g_shmap_arena g_shmap_store.arena
#define g_shmap_arena_len g_shmap_store.used
#define g_shmap_arena_cap g_shmap_store.reserved

"#,
    )?;
    splice(
        src,
        "static uint8_t shmap_stage_id_bytes(",
        "static NSString *shmap_stage_only(",
        r#"static const shmap_tbl_ent *shmap_tbl_find_bytes(const char *key, size_t klen) {
    return feo_shmap_find(&g_shmap_store, key, klen);
}
"#,
    )?;
    splice(
        src,
        "static NSUInteger shmap_parse_bytes(",
        "static NSUInteger shmap_parse_lines(",
        r#"static NSUInteger shmap_parse_bytes(const char *buf, size_t len, uint8_t lib_idx) {
    feo_shmap_cursor row = {0};
    while (feo_shmap_parse(&g_shmap_store, buf, len, lib_idx, lib_idx && g_shmap.count, &row)) {
        NSString *ks = [[NSString alloc] initWithBytes:row.name length:row.name_len encoding:NSUTF8StringEncoding];
        if (!row.id) {
            NSString *ss = [[NSString alloc] initWithBytes:row.stage length:row.stage_len encoding:NSUTF8StringEncoding];
            if (!ks || !ss || (lib_idx && shmap_stage_only(ks))) continue;
            if (!g_shmap) g_shmap = [NSMutableDictionary dictionary];
            g_shmap[ks] = ss;
            if (lib_idx) {
                if (!g_shlib) g_shlib = [NSMutableDictionary dictionary];
                g_shlib[ks] = @(lib_idx);
            }
            row.added++;
            continue;
        }
        if (row.deferred) {
            if ((ks && g_shmap[ks]) || !feo_shmap_insert(&g_shmap_store, &row, lib_idx)) continue;
            row.added++;
        }
        if (row.upscale) {
            if (!g_up_keys) g_up_keys = [NSMutableSet set];
            if (ks) [g_up_keys addObject:ks];
        }
    }
    return row.added;
}
"#,
    )?;
    // A bank retains a stable shared contents pointer until renderer teardown.
    // Capture it as the slice is filled, outside the Rust lookup and rehash.
    splice(
        src,
        "    uint8_t dedicated;\n} c1_dedup_ent;",
        "static void c1_store(NvShader *o)",
        r#"    uint8_t dedicated;
    const uint8_t *bytes;
} c1_dedup_ent;
typedef struct { c1_dedup_ent *entries; size_t capacity, count; } feo_c1_table;
_Static_assert(sizeof(c1_dedup_ent) == 48 && offsetof(c1_dedup_ent, len) == 32 &&
    offsetof(c1_dedup_ent, bytes) == 40 && sizeof(feo_c1_table) == 24,
    "Unexpected constant bank ABI");
static feo_c1_table g_c1_cache;
#define g_c1_dedup g_c1_cache.entries
#define g_c1_dedup_cap g_c1_cache.capacity
#define g_c1_dedup_n g_c1_cache.count
extern int feo_c1_zero(const uint8_t *, size_t);
extern const c1_dedup_ent *feo_c1_find(const feo_c1_table *, const uint8_t *, size_t, int, uint64_t *);
extern void feo_c1_put(feo_c1_table *, const c1_dedup_ent *);

"#,
    )?;
    splice(
        src,
        "    if (len <= C1_DECL_SIZE) {",
        "    NSString *guardKey =",
        r#"    if (len <= C1_DECL_SIZE && feo_c1_zero(o->rf.c1, len)) {
        o->c1_zero = 1;
        free(o->rf.c1); o->rf.c1 = NULL;
        os_unfair_lock_unlock(&g_c1_lock);
        return;
    }
"#,
    )?;
    splice(
        src,
        "    uint64_t h = c1_bytes_hash(",
        "    if (prev) {",
        "    uint64_t h;\n    const c1_dedup_ent *prev = feo_c1_find(&g_c1_cache, o->rf.c1, len, dedicated, &h);\n",
    )?;
    splice(
        src,
        "    memcpy((uint8_t *)b.contents + off, o->rf.c1, len);",
        "    g_c1_bank_off +=",
        "    uint8_t *bytes = (uint8_t *)b.contents + off;\n    memcpy(bytes, o->rf.c1, len);\n",
    )?;
    splice(
        src,
        "    c1_dedup_put_locked(",
        "    free(o->rf.c1);",
        r#"    c1_dedup_ent entry = {h, b, o->c1_gpu, off, (uint16_t)len, (uint8_t)dedicated, bytes};
    feo_c1_put(&g_c1_cache, &entry);
"#,
    )
}
