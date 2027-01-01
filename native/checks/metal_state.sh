#!/bin/sh
# Test render-target decisions and regrouping at the installed ABI. Both
# implementations read the same synthetic commands without a Metal device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_state.XXXXXXXX")
trap 'rm -r "$work"' EXIT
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

extract() {
    awk '
        /^static inline void tex_lsize\(/ { emit = 1 }
        /^\/\/ In-place upgrade:/ { emit = 0 }
        /^static int rt_slot_same\(|^_Static_assert\(sizeof\(p_set_rt\) ==/ { emit = 1 }
        /^\/\/ The layers an attached render target/ { emit = 0 }
        /^static inline int state_ne\(|^#define FEO_STATE_OFF/ { emit = 1 }
        /^static inline void state_vbuf_range\(/ { emit = 0 }
        /^extern void rt_sub\(|^extern int tex_storage_overlap\(/ { print }
        /^static int view_same\(|^static const char \*g_rt_diff;/ { emit = 1 }
        /^static int g_sm_m =/ { emit = 0 }
        /^(static|extern) int sm_nc\(/ { emit = 1 }
        /^static int draw_samples_rt\(NvProg \*pr\);/ { emit = 0 }
        /^static int rg_rt\(/ { emit = 1 }
        /^static int rg_prog_ok\(/ { emit = 0 }
        /^static uint64_t rg_op_sig\(|^_Static_assert\(OP_JUMP ==/ { emit = 1 }
        /^static void sm_plan\(/ { emit = 0 }
        /^(static|extern) int tex_storage_overlap_direct\(/ { emit = 1 }
        /^static int g_samples_fb_left;/ { emit = 0 }
        /^static int dsr_pool_span\(|^typedef struct .* feo_pool_cache;/ { emit = 1 }
        /^static int dsr_sbuf_hits_rt\(/ { emit = 0 }
        /^static void rt_sub\(.*\{/ { emit = 1 }
        /^\/\/ The readable-tile version of fragment shader/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/state.h"
}

# Only the registry, mode switches and memory-pool callbacks are mocked.
# Export the same observations from the pinned and adapted static functions.
cat > "$work/bridge.c" <<'C'
#include <assert.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/param.h>
#include <time.h>
#include "nvn_obj.h"

#ifdef PIN
#define API(name) pin_##name
#define nvn_sparse_ranges_overlap pin_sparse_ranges_overlap
#define nvn_sparse_read_alias pin_sparse_read_alias
#define LOCAL static
#else
#define API(name) port_##name
#define LOCAL
#endif
typedef struct { uint64_t rgba[4]; } MTLClearColor;
typedef int NvProg;
typedef size_t NSUInteger;
static uint64_t g_stat_pass;
static void log_stub(const char *fmt, ...) { (void)fmt; }
static struct { p_set_rt rt; uint8_t clear_c[8]; MTLClearColor cc[8]; uint64_t clear_c_bar[8]; } R;
static struct {
    const prog_t *prog, *bst[5]; int tf_on, rast_discard;
    blend_st blend[8]; color_st color; chmask_st chmask; ms_st ms; poly_st poly; ds_st ds;
    va_st attr[32]; int nattr; vs_st stream[16]; int nstream;
} S;
static unsigned g_ed_dirty, g_vbuf_dirty, g_dss_dirty, g_vattr_gen, g_vstream_gen, pgen, vgen;
enum { ED_CULL=1, ED_WIND=2, ED_FILL=4, ED_BIAS=8, ED_CLIP=16 };
#define PSO_DIRTY() (++pgen)
#define PSO_DIRTY_V() (++vgen)
static struct { size_t tw, th; uint32_t samples; } g_pass;
static struct { int ok; tex_t t; } g_treg[2];
static int g_ntreg = 2, flags, g_rmu;
static uint64_t generation, lookups;
static void os_unfair_lock_lock(int *p) { assert(!*p); *p = 1; }
static void os_unfair_lock_unlock(int *p) { assert(*p); *p = 0; }
static uint64_t bound_handle(uint64_t h) { return h; }
static int bound_tex_id(uint64_t h) { return (int)(h & 7) - 1; }
static int rg_prog_ok(NvProg *p) { return !!*p; }
static int rg_on(void) { return 1; }
static int ubd_on(void) { return flags & 8; }
static int sw_on(int mode) { return flags & mode; }
static int sw_mode(const char *key, int d) {
    (void)d;
    return strstr(key, "SUB_DEPTH") ? 1 : strstr(key, "SUBSET") ? 2 : 4;
}
static uint32_t gpu_samples(uint32_t n) { return n > 4 ? 4 : n; }
#ifdef PIN
static int nvn_fmt_bc(uint32_t f) { return f >= 0x41 && f <= 0x50; }
#else
uint64_t cpu_ns(void) { return clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID); }
#endif
static uint64_t pool_gen_cur(void) { return generation; }
LOCAL int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) {
    lookups++;
    if (!a) return 0;
    *lo = a & ~0x7fffffull;
    *hi = *lo + (a == 1 ? 0 : 0x800000);
    return 1;
}
LOCAL int nvn_sparse_ranges_overlap(uint64_t a, uint64_t n, uint64_t b, uint64_t m) {
    return ((a ^ b) & 0xfffff) == 0 && n && m;
}
LOCAL int nvn_sparse_alias(uint64_t a, uint64_t b) { return (a ^ b) & 1; }
LOCAL int nvn_sparse_read_alias(uint64_t a, uint64_t b) { return ((a ^ b) >> 1) & 1; }
#define MLOG log_stub
#define PD log_stub
#include "state.h"

#define PUT(x) (*out++ = (uint64_t)(x))
void API(bind)(unsigned op,const void *p,uint64_t *out) {
    g_ed_dirty = g_vbuf_dirty = g_dss_dirty = 0;
    switch (op) {
        case OP_BIND_STATE: state_bind_state(p); break;
        case OP_BIND_VATTR: state_bind_vattr(p); break;
        case OP_BIND_VSTREAM: state_bind_vstream(p); break;
        default: abort();
    }
    PUT(g_ed_dirty); PUT(g_vbuf_dirty); PUT(g_dss_dirty); PUT(g_vattr_gen); PUT(g_vstream_gen);
    PUT(pgen); PUT(vgen);
    memcpy(out, (char *)&S + offsetof(typeof(S),blend), sizeof S - offsetof(typeof(S),blend));
}
static int why(void) {
    if (!g_rt_diff) return 0;
    const char *reasons[] = {"n", "depth", "dview", "color", "cview", "old"};
    for (int i = 0; i < 6; i++) if (!strcmp(g_rt_diff, reasons[i])) return i + 1;
    abort();
}
void API(targets)(const p_set_rt *a, const p_set_rt *b, uint32_t seed, uint64_t *out) {
    flags = seed;
    g_pass.tw = 64 >> (seed % 3); g_pass.th = g_pass.tw; g_pass.samples = 1 + (seed % 2);
    PUT(rt_ncolor(a)); PUT(sm_nc(a)); PUT(rt_dup_has(a));
    PUT(rt_same(a,b)); PUT(why());
    g_rt_diff = "old"; PUT(rt_leads(a,b)); PUT(why());
    g_rt_diff = "old"; PUT(rt_prefix(a,b)); PUT(why());
    int sl = -5;
    PUT(sm_rt_slice(a,b,&sl)); PUT(sl);
    R.rt = *a;
    for (int i = 0; i < 8; i++) {
        R.clear_c[i] = (seed >> i) & 1;
        R.clear_c_bar[i] = (seed ^ i) % 5;
        R.cc[i].rgba[0] = 100 + i;
        PUT(rt_dup_slot(a,i));
        for (int j = 0; j < 8; j++) {
            PUT(rt_slot_same(a,i,j)); PUT(rt_slot_same_fmt(a,i,j));
            PUT(tex_storage_overlap(a->color[i], b->color[j]));
            PUT(tex_storage_overlap_direct(a->color[i], b->color[j]));
        }
    }
    for (int i = 0; i <= 8; i++) {
        int lv; uint64_t serial;
        rt_sub(a,i,&serial,&lv,&sl);
        PUT(serial); PUT(lv); PUT(sl);
    }
    uint8_t omit = rt_dup_omit(a,seed);
    PUT(omit); PUT(rt_dup_next_omit(a,omit,seed >> 8));
    rt_dup_clear_transfer(omit);
    for (int i = 0; i < 8; i++) { PUT(R.clear_c[i]); PUT(R.clear_c_bar[i]); PUT(R.cc[i].rgba[0]); }
}
void API(spans)(uint64_t gen, uint64_t a, uint64_t b, int n, const uint64_t *lo, const uint64_t *hi, uint64_t *out) {
    generation = gen;
    uint64_t x = 7, y = 8;
    PUT(dsr_pool_span(a,&x,&y)); PUT(x); PUT(y); PUT(lookups);
    PUT(dsr_range_hits_rt(a,b,n,lo,hi,4096,1ull << 30,gen & 1,gen & 2,gen & 4,gen & 8));
}
void API(scan)(const p_set_rt *rt, const uint8_t *p, int seed, uint64_t *out) {
    flags = seed;
    int lo, hi; uint64_t mask;
    PUT(sm_scan(p,rt,rt->cview[0].min_layer,&lo,&hi,&mask));
    PUT(lo); PUT(hi); PUT(mask);
}
const uint8_t *API(plan)(const p_set_rt *rt, const uint8_t *p, const tex_t *other, int policy, uint64_t *out) {
    R.rt = *rt;
    S.prog = S.bst[0] = S.bst[1] = (const prog_t *)rt;
    S.bst[2] = policy & 1 ? S.prog : NULL;
    S.tf_on = policy & 2; S.rast_discard = policy & 4;
    g_treg[0].ok = g_treg[1].ok = 1; g_treg[0].t = *other; g_treg[1].t = *rt->color[0];
    NvProg pr = !(policy & 8);
    const uint8_t *r = rg_plan(p, &pr);
    PUT(g_rg_runs); PUT(g_rg_segs); PUT(g_rg_next);
    if (r) { PUT(g_rg_cap[(g_rg_next - 1) % RG_BUFS]); assert(!rg_plan(r,&pr)); }
    assert(!g_rmu && !g_rg_redirect);
    return r;
}
void API(release)(void) {
    for (int i = 0; i < RG_BUFS; i++) { free(g_rg_buf[i]); g_rg_buf[i] = NULL; g_rg_cap[i] = 0; }
}
#ifdef PIN
uint64_t pin_sig(uint32_t op, const void *p) { return rg_op_sig(op,p); }
#endif
C
compile() {
    "${CC:-clang}" -Wall -Wextra -Werror -O2 -mcpu="$cpu" -I"$nvn" -I"$nvn/include" -I"$work" \
        $sanitize_c -c "$work/bridge.c" "$@"
}
set --
sanitize_c=""
case ${FEO_SANITIZER:-} in
    "") ;;
    # Apple Clang and rustc ship different ASan runtimes. Instrument C with UBSan traps.
    address) sanitize_c="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
extract "$nvn"
compile -DPIN -o "$work/reference.o"
extract "$stage"
grep -q 'extern const uint8_t \*feo_rg_plan' "$work/state.h"
compile -o "$work/port.o"
rustc "$@" --edition 2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings \
    native/checks/metal_state.rs -Clink-arg="$work/reference.o" -Clink-arg="$work/port.o" -o "$work/check"
"$work/check"
