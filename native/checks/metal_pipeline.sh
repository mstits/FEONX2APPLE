#!/bin/sh
# CPU comparisons using synthetic descriptors, heap objects and NVN reflection.
# No Metal device or shader library is opened.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_pipeline.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

cat > "$work/driver.m" <<'OBJC'
#import <Metal/Metal.h>
#include <math.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#include "nvn_pso_ds.h"
#include "nvn_hmap.h"
#include "dmsh_abi.h"
#include "keys.h"
static struct {
    const prog_t *prog, *bst[5];
    va_st attr[32]; vs_st stream[16]; int nattr;
    struct { uint32_t logic_op, blend_en, alpha_func; } color;
    struct { uint32_t mask; } chmask;
    int rast_discard; blend_st blend[8];
} S;
static struct { uint32_t cfmt[8]; } g_pass;
typedef struct { nvn_refl rf; int has_logic, u_logic, u_alpha, u_dual, has_alpha; } NvShader;
typedef struct { uint32_t v, f; } sb_pair;
static int half_enabled, enabled;
static uint64_t warnings;
static _Atomic uint64_t g_pp_kicked;
#define RED_ONCE(x, ...) do { warnings = warnings * 37 + (x); } while (0)
#define LOG(...) ((void)0)
#define MLOG(...) dm_log(__VA_ARGS__)
void dm_log(const char *format, ...) { (void)format; }
#define VB_SLOT(st) ((st) < 14 ? 16 + (st) : (st))
static int bz_on(void) { return enabled; }
static int rop_on(void) { return enabled; }
static int rop_f16_need(void) { return half_enabled; }
static inline unsigned vbuf_bias_of(uint32_t bias, unsigned stream) {
    return stream < 16 ? (bias >> (2u * stream)) & 3u : 0u;
}
typedef struct {
    uint64_t pixelFormat, writeMask, blendingEnabled;
    uint64_t sourceRGBBlendFactor, destinationRGBBlendFactor, sourceAlphaBlendFactor, destinationAlphaBlendFactor;
    uint64_t rgbBlendOperation, alphaBlendOperation;
} TestColor;
typedef struct { TestColor colorAttachments[8]; } TestDesc;
typedef struct {
    struct { uint64_t format, offset, bufferIndex; } attributes[31];
    struct { uint64_t stride, stepFunction, stepRate; } layouts[31];
} TestVertices;
enum { PROG_ST_MESH = 64, PROG_ST_UNKNOWN = 128 };
static uint64_t serial = 10000, deleted;
static void prog_serial_del(uint64_t value) { deleted = deleted * 97 + value; }
static uint8_t prog_stage_mask(const prog_t *p) { return p->nstage; }
#include "driver.h"

void test_stages(unsigned id, int stages, uint64_t *out) {
    static prog_t source[1024];
    if (id) {
        source[id].serial = id % 53 == 0 ? 0 : (id + 1) / 2;
        source[id].nstage = id;
    }
    const prog_t *p = bind_stages(id ? source + id : NULL, stages);
    *out++ = p ? p->serial : UINT64_MAX;
    *out++ = S.prog == p; S.prog = p;
    *out++ = deleted; *out++ = serial;
    for (int s = 0; s < 5; s++) *out++ = S.bst[s] ? S.bst[s] - source : 0;
}

uint64_t test_blend(uint64_t w) {
    blend_st x;
    memcpy(&x, &w, 8); x = adv_blend(x); memcpy(&w, &x, 8);
    return w;
}
void test_pipeline(const uint64_t *words, uint64_t *out) {
    NvShader shader = {0};
    unsigned flags = words[0];
    shader.rf.fcols_known = (flags >> 0) & 1;
    shader.rf.color_known = (flags >> 1) & 1;
    shader.rf.omap_known = (flags >> 2) & 1;
    shader.rf.fcols = words[1]; shader.rf.scols = words[1] >> 8; shader.rf.ucols = words[1] >> 16;
    shader.rf.color_mask = words[1] >> 24; shader.rf.omap = words[1] >> 32;
    shader.has_logic = (flags >> 3) & 1; shader.u_logic = (flags >> 4) & 1;
    shader.u_alpha = (flags >> 5) & 1; shader.u_dual = (flags >> 6) & 1; shader.has_alpha = (flags >> 7) & 1;
    S.color.logic_op = flags >> 8 & 15; S.color.alpha_func = flags >> 12 & 15;
    S.color.blend_en = words[2] & 255; S.chmask.mask = words[2] >> 32;
    S.rast_discard = (flags & 0x30000) == 0;
    S.nattr = words[3] % 33;
    enabled = (flags & 0xc0000) != 0;
    half_enabled = flags >> 20 & 1;
    int merged = flags >> 21 & 1, on = flags >> 22 & 3;
    int dual = flags >> 24 & 1, dual_fn = flags >> 25 & 1;
    NvShader *fs = (flags >> 26 & 7) == 0 ? NULL : &shader;
    int fsfn = (flags >> 29 & 7) == 0;
    p_set_rt rt = {.n = ((int)(words[4] % 12)) - 1};
    pso_key key = {.chmask = S.chmask.mask, .blend_en = S.color.blend_en};
    for (int i = 0; i < 8; i++) {
        key.cfmt[i] = g_pass.cfmt[i] = words[8 + i];
        key.lmap[i] = words[8 + i] >> 32;
        memcpy(&S.blend[i], words + 16 + i, 8);
        key.blend[i] = S.blend[i];
        if ((words[4] >> (i + 8)) & 1) rt.color[i] = (const tex_t *)&rt;
    }
    for (int i = 0; i < 16; i++) {
        S.stream[i].stride = words[24+i] % 96;
        S.stream[i].divisor = (words[24+i] >> 16) % 5;
    }
    shader.rf.nv = 1 + words[5] % 24;
    for (int i = 0; i < 32; i++) {
        uint64_t w = words[40+i];
        S.attr[i].fmt = w;
        S.attr[i].offset = (w >> 8) % 128; S.attr[i].stream = (w >> 16) % 16;
        shader.rf.v[i].loc = i;
        shader.rf.v[i].ct = (w >> 24) % 3;
        shader.rf.v[i].nvn = (w >> 32) % 34;
        for (int j = 0; j < 3; j++) shader.rf.v[i].sh[j] = (w >> (40+j) & 1) ? 24 + j : 255;
    }
    warnings = 0;
    const uint8_t *map = merged ? key.lmap : NULL;
    uint64_t s = words[6];
    *out++ = stencil_face_may_write(s, s >> 8, s >> 16 & 15, s >> 20 & 7, s >> 23 & 7, s >> 26 & 7, s >> 29 & 1);
    *out++ = rt_draw_write_slots(&rt, fs);
    uint32_t cls = 0;
    *out++ = pso_cls_cfmt(key.cfmt, &shader, &cls); *out++ = cls;
    *out++ = key.atest = atest_key(fs, key.cfmt, map);
    *out++ = key.logic = lop_key(&key, fs, merged);
    *out++ = pso_reads_src1(&key, merged);
    *out++ = pso_key_keeps_src1_mrt(&key, fs);
    *out++ = bz_word_for(key.cfmt, map, key.blend_en, key.blend);
    *out++ = rop_word_for(key.cfmt, map, key.blend_en, key.blend, key.logic);
    *out++ = mtl_color_write_mask(words[7] & 255, words[7] >> 8);
    uint32_t masks[36] = {0};
    test_masks(masks);
    memcpy(out, masks, sizeof masks); out += sizeof masks / 8;
    test_layout(&key, &shader, merged);
    pso_key_vbuf_bias(&key, words[3] >> 32);
    memcpy(out, &key, sizeof key); out += sizeof key / 8;
    TestDesc d = {0};
    test_colors(&key, fs, merged, dual, dual_fn, fsfn, &d);
    memcpy(out, &d, sizeof d); out += sizeof d / 8;
    TestVertices vd = {0};
    test_vertices(&key, &shader.rf, on, &vd);
    memcpy(out, &vd, sizeof vd); out += sizeof vd / 8;
    *out = warnings;
}

void test_pending(const uint64_t *words, uint64_t *out) {
    pso_key key = {0};
    int spec = words[0] % 3;
    int duplicate = words[1] % 768;
    for (int i = 0; i < PSO_PEND_MAX; i++) {
        uint64_t w = words[i + 2];
        g_pp[i].used = (words[0] & 4) || (w & 63);
        g_pp[i].done = (words[0] & 8) || (w & 64);
        g_pp[i].demand = (w >> 7) & 1;
        g_pp[i].taking = (w >> 8) & 1;
        g_pp[i].order = w >> 9;
        g_pp[i].k.chmask = i == duplicate ? 0 : i + 1;
    }
    uint32_t generation = 0;
    *out++ = pso_pend_find(&key);
    *out++ = pso_pend_slot(&key, spec, &generation);
    *out++ = generation; *out = pso_pend_find(&key);
}

static int alive;
@interface TestObject : NSObject { @public uint32_t tag; } @end
@implementation TestObject
- (void)dealloc { --alive; }
@end
static uint64_t retired;
static void retire(id o) { retired = retired * 131 + ((TestObject *)o)->tag; }
static void release_obj(void *value) { CFRelease(value); }
static uint32_t tag(void *p) { return p ? ((__bridge TestObject *)p)->tag : 0; }
void test_cache(uint64_t w, unsigned seq, uint64_t *out) {
    static nvn_hmap hot = {.klen = 8}, warm = {.klen = 8}, evict = {.klen = 8}, trimmed = {.klen = 8};
    uint64_t k = w & 127;
    int eligible = -1;
    @autoreleasepool {
        if (!seq) {
            nvn_hm_clear(&hot, release_obj);
            nvn_hm_clear(&warm, release_obj);
            for (int i = 0; i < 4; i++) {
                nvn_hmap *m = ((nvn_hmap *[]){&hot, &warm, &evict, &trimmed})[i];
                free(m->keys); free(m->vals);
            }
        } else if (seq % 197 == 0) {
            *out = pso_gen_drain_warm(&warm, &trimmed, retire, nil);
        } else if (seq % 67 == 0) {
            NSMutableArray *drop = (seq & 1) ? [NSMutableArray array] : nil;
            *out = pso_gen_rotate(&hot, &evict, &warm, &trimmed, retire, drop);
            for (id o in drop) retire(o);
        } else if (w & 128) {
            TestObject *o = [TestObject new]; alive++; o->tag = seq;
            pso_gen_put(&hot, &evict, &warm, &k, o, (w >> 8) & 1);
        } else if (w & 256) {
            *out = tag(pso_gen_get_ex(&hot, &evict, &warm, &k, &eligible));
        } else {
            *out = tag(pso_gen_peek(&hot, &warm, &k));
        }
    }
    out[1] = eligible; out[2] = retired; out[3] = alive;
    out[4] = hot.n; out[5] = warm.n; out[6] = evict.n; out[7] = trimmed.n;
}
OBJC
{
    sed -n '/^typedef struct {/,/^static inline va_st pso_key_attr/{ p; /^static inline va_st pso_key_attr/q; }' "$nvn/nvn_pso_skey.h"
    sed -n '/^static inline void pso_key_norm(/,/^}/p' "$nvn/nvn_pso_skey.h"
    sed -n '/^static inline void hm_put_id(/,/^static inline void hm_del_id(/p' "$nvn/nvn_owner.h"
} > "$work/keys.h"
# Keep the real plan construction on both sides. Replace only the descriptor
# property storage with plain records, so the CPU tests need no GPU.
extract() {
    sed -n '/^static int pf_is_float(.* {/,/^}/p; /^static int pf_int_kind(.* {/,/^}/p' "$nvn/nvn_mtl.m" > "$work/driver.h"
    awk '
        # Exercise real probe and replacement code. Construct a deterministic
        # serial in place of compiling a Metal program for a missing tuple.
        /^static const prog_t \*bind_stages\(/ { combining = emit = 1 }
        /^    uint64_t keys\[512\]\[5\];/ { print "typedef struct {"; emit = 1 }
        /^static void feo_program_build\(/ { building = 1 }
        emit && /^    NvProg \*o = \[NvProg new\];/ {
            if (building) print "    out->serial = ++serial;"
            else print "    memcpy(cs[i], cur_s, sizeof cur_s); cp[i].serial = ++serial;"
            skipping = 1; next
        }
        skipping && building && /^}/ { building = skipping = 0 }
        skipping && /^    uint32_t ip = slot0/ { skipping = 0 }
        skipping || /MLOG\("per-stage program binding/ {next}
        combining && /^}/ { print; combining = emit = 0; next }
        /^static int vattr_bytes\(/ { emit = 1 }
        /^\/\/ The last element a draw reads/ { emit = 0 }
        /^static int blend_is_src1\(int f\);|^extern uint8_t feo_pipeline_written/ { emit = 1 }
        /^static inline int stencil_draw_may_write/ { emit = 0 }
        /^\/\/ \*_UI2F \/ \*_I2F formats/ { emit = 1 }
        /^\/\/ Shadow inputs instead/ { emit = 0 }
        /^static inline int vin_fmt\(/ { emit = 1 }
        /^\/\/ Shared descriptor \/ draw routing:/ { emit = 0 }
        /^static int vconv_wanted\(/ { emit = 1 }
        /^\/\/ Whether the pipeline for key/ { emit = 0 }
        /^static MTLVertexFormat vfmt\(|^_Static_assert\(sizeof\(pso_key\) == 424/ { emit = 1 }
        /^static int mtl_bfac_is_src1/ { emit = 0 }
        /^static blend_st adv_blend\(blend_st b\);|^static int pso_key_keeps_src1_mrt/ { emit = 1 }
        /^\/\/ Pipeline: cached by/ { emit = 0 }
        /^(static inline|extern) void \*pso_gen_peek/ { emit = 1 }
        /^static nvn_hmap g_pso_fail/ { emit = 0 }
        /^extern int feo_pipeline_classes|^static int pso_cls_cfmt/ { emit = 1 }
        /^static int pso_cls\(/ { emit = 0 }
        /^static inline int atest_on\(/ { emit = 1 }
        /^static os_unfair_lock g_at_lock/ { emit = 0 }
        /^extern uint32_t feo_pipeline_zero|^static uint32_t bz_word_for/ { emit = 1 }
        /^static uint32_t bz_word\(/ { emit = 0 }
        /^extern uint32_t feo_pipeline_round|^static uint32_t rop_class/ { emit = 1 }
        /^static uint32_t rop_word\(/ { emit = 0 }
        /^static inline int lop_on\(void\) {/ { emit = 1 }
        /^static os_unfair_lock g_lo_lock/ { emit = 0 }
        /^extern void feo_pipeline_masks|^static void uint_chan_masks/ { emit = 1 }
        /^static void lo_bind\(/ { print "static void test_masks(uint32_t *v) {"; emit = 0; next }
        /^    uint32_t v\[36\] = {S.color.logic_op}/ { emit = 1; next }
        emit && /^    if \(!gpu \|\| pass != g_pass.serial \|\| memcmp\(v, last, sizeof v\)\)/ { print "}"; emit = 0 }
        /^(static inline|extern) MTLColorWriteMask mtl_color_write_mask/ { emit = 1 }
        /^static MTLRenderPipelineDescriptor \*pso_desc\(/ { emit = 0 }
        /^    if \(fs && fs->rf.reads_prim_id\) d.label = PSO_WHOLE/ {
            print "static void test_colors(const pso_key *k, NvShader *fs, int merged, int dual, int dual_fn, int fsfn, TestDesc *dst) { TestDesc d = {0};"
            color = emit = 1; next
        }
        color && /^    d.depthAttachmentPixelFormat = / { print "*dst = d; }"; color = emit = 0 }
        color && /MTLRenderPipelineColorAttachmentDescriptor \*c = d.colorAttachments/ { print "TestColor *c = &d.colorAttachments[i];"; next }
        color { gsub(/c\./, "c->") }
        /^    #define ZERO_ATTR\(|^    feo_vertex_slot slots\[31\] = / {
            print "static void test_vertices(const pso_key *k, const nvn_refl *rf, int on, TestVertices *dst) { TestVertices vd = {0};"
            if (/#define/) print "int nconv = 0;"
            vertex = emit = 1
        }
        vertex && /^    d.vertexDescriptor = vd;/ { print "*dst = vd; }"; vertex = emit = 0 }
        /^static void pso_key_fill\(/ { layout = 1 }
        layout && /^    (const nvn_refl \*rf = &vs->rf;|extern void feo_pipeline_layout)/ {
            print "static void test_layout(pso_key *k, NvShader *vs, int lmap) {"
            emit = 1; layout = 0
        }
        /^\/\/ ---- Parallel precompile/ { emit = 0 }
        /^#define PSO_PEND_MAX |^enum { PSO_PEND_ACTIVE = |^static struct { pso_key k; .* } g_pp\[/ { print; next }
        /^_Static_assert\(PSO_PEND_MAX == |^static int pso_pend_find\(/ { emit = 1 }
        /^static int hybrid_on\(void\);/ { emit = 0 }
        /^static int pso_pend_slot\(/ { pending = emit = 1 }
        emit { sub(/__unsafe_unretained NvShader/, "NvShader"); print }
        pending && /^}/ { exit }
    ' "$1/nvn_mtl.m" >> "$work/driver.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    if [ "$side" = reference ]; then
        extract "$nvn"
    else
        extract "$stage"
        grep -q 'extern void feo_pipeline_colors' "$work/driver.h"
        set -- "$@" --cfg pipeline_port
    fi
    "${CC:-clang}" -mcpu="$cpu" -Wall -Wextra -Werror -Wno-unused-function -Wno-sign-compare -O2 \
        -I"$nvn" -I"$nvn/include" -fobjc-arc -c "$work/driver.m" -o "$work/driver.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/driver.o" -lobjc -lframework=Foundation -lframework=CoreFoundation \
        native/checks/metal_pipeline.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal pipeline matched 512 blend modes and flags, 2,048 descriptors, 512 pending tables, 8,192 randomized stage binds and 8,192 cache operations'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    "$work/reference" --bench "$work"
fi
