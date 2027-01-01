// SPDX-License-Identifier: MIT
// All objects and callbacks are synthetic. Keep the pinned C layout routines
// independent from the Rust implementations used by the port.
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include "nvn_protos.h"
#define nvn_tex_layout ref_layout
#define nvn_tex_data_size ref_data_size
#define nvn_tex_level_offset ref_level_offset
#define nvn_tex_level_gobs ref_level_gobs
#define nvn_tex_level_tiles ref_level_tiles
#define nvn_tex_sparse_tiles ref_sparse_tiles
#define nvn_tex_storage_class ref_storage_class
#define nvn_tbuf_rows ref_tbuf_rows
#define g_nvn_fmt_lut ref_fmt_lut
#include "nvn_obj.h"
#include "nvn_tex.c"

_Static_assert(sizeof(tex_builder_t) == 96 && sizeof(tex_t) == 128, "texture ABI");
_Static_assert(sizeof(view_t) == 16 && sizeof(NVNtextureSparseTileLayout) == 32, "view ABI");
_Static_assert(offsetof(pool_t, asked) == 36, "pool ABI");

_Static_assert(sizeof(NVNtextureBuilder) == 128 && sizeof(NVNtexture) == 192 &&
               sizeof(NVNtextureView) == 40 && sizeof(NVNmemoryPool) == 256 &&
               sizeof(NVNdevice) == 0x3000 && sizeof(NVNpackagedTextureLayout) == 8, "SDK storage");
_Static_assert(offsetof(tex_builder_t, swz) == 90 && offsetof(tex_t, swz) == 46 &&
               offsetof(tex_t, pool) == 96 && offsetof(tex_t, serial) == 120, "texture fields");
_Static_assert(NVN_FORMAT_STENCIL8 == 0x31 && NVN_FORMAT_DEPTH24 == 0x33 &&
               NVN_TEXTURE_FLAGS_ZCULL_SUPPORT_STENCIL == 0x400, "NVN constants");

extern int dm_sdk_ounce(void);
extern void feo_nvn_vpool_taken(const void *);
extern void mtl_pool_addressed(const void *, uint64_t);
extern void mtl_vtouch_add(const void *, uint64_t);

// Stable Rust cannot define a C variadic callback. Format each call here
// and let Rust compare the complete log and ordering for both implementations.
extern void fixture_log(int host, const char *line, int length);
static void capture(int host, const char *fmt, va_list args) {
    char line[384] = {0};
    int n = vsnprintf(line, sizeof line, fmt, args);
    fixture_log(host, line, n);
}
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    capture(1, fmt, args);
    va_end(args);
}
static void ref_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    capture(0, fmt, args);
    va_end(args);
}

#define LOG(...) ref_log("[dm] " __VA_ARGS__)
#define vpool_taken feo_nvn_vpool_taken
#define NVN_NOPROTO(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    ret ref_##name(__VA_ARGS__)
#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), NVNT_##name), #name); \
    ret ref_##name(__VA_ARGS__)
#include "reference.inc"
