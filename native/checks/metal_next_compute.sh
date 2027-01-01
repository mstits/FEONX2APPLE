#!/bin/sh
# Compare the replay scanner and its actual callback table against the pin.
# Share the deterministic command corpus and CPU-only renderer fixture with
# metal_pass, including attachment selection and callback count checks.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_next_compute.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
for stage in metal_driver_pr23 metal_driver; do
    dir="$work/$stage"
    mkdir -p "$dir/dm/gfx/nvn"
    cp "$nvn/nvn_mtl.m" "$dir/dm/gfx/nvn/"
    for part in formats metal_ops "$stage"; do
        "$install" adapt "$part" "$dir"
    done
done
sed -n '/^#import <Metal\/Metal.h>/,/^OBJC$/ { /^OBJC$/!p; }' native/checks/metal_pass.sh >"$work/fixture.m"
compile() {
    side=$1 src=$2
    set --
    case ${FEO_SANITIZER:-} in
        "") ;;
        address) if [ "$side" = pin ]; then set -- -fsanitize=address; fi ;;
        *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
    esac
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Werror -Wno-ignored-attributes -Wno-unused-function -Wno-unused-variable \
        -fobjc-arc -I"$work" -I"$nvn" -I"$nvn/include" -c "$work/fixture.m" "$@" -o "$work/$side.o"
    if [ "${FEO_SANITIZER:-}" = address ]; then
        # Keep Apple's and Rust's AddressSanitizer runtimes separate.
        if [ "$side" = pin ]; then
            rt=$("${CC:-clang}" -print-resource-dir)/lib/darwin
            set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
        else
            set -- +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi
    fi
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" --cfg feo_host_msl \
        -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation "$src" -o "$work/$side"
    "$work/$side" >"$work/$side.out"
}
extract() {
    awk '
        /^static const uint8_t \*g_exec_next;/ { emit = 1 }
        /^static void vis_need_scan\(/ { emit = 0 }
        /^static int draw_binding_op\(/ { emit = 1 }
        /^static int fd_read_ubo_f32\(/ { emit = 0 }
        /^static int fd_decode_vattr_f4\(/ { emit = 1 }
        /^#include "nvn_accel.inc"/ { exit }
        emit { print }
    ' "$1" >"$work/scan.h"
}
extract "$nvn/nvn_mtl.m"
# Add draw-time checks to the same renderer model. Trace pass boundaries,
# sampled attachments and texture dimension queries as well as mask values.
sed -e 's/int fsp_pass,/uint16_t unused_dc; int fsp_pass,/' \
    -e 's/p_set_rt rt; int has_sc;/p_set_rt rt; uint8_t clear_c[8]; int has_rt, has_sc;/' \
    -e 's/#define lop_on() 0/static int lop_on(void) { return option(12); }/' \
    -e 's/#include "scan.h"/#include "draw.h"\
#include "scan.h"/' "$work/fixture.m" >"$work/all.m"
mv "$work/all.m" "$work/fixture.m"
cat >"$work/draw.h" <<'OBJC'
static void *g_enc;
static struct { int hd; } g_pass;
static unsigned trace, splits;
static void rp_end(void) { splits++; }
#define PD(...) ((void)0)
#undef draw_samples_rt
static int draw_samples_rt(NvProg *pr) {
    trace = trace * 257 + (g_samples_fb_left << 5) + (R.rt.depth != NULL);
    for (int i=0; i<8; i++) trace = trace * 3 + (R.rt.color[i] != NULL);
    return option(10);
}
static int rt_slot_same(const p_set_rt *t,int a,int b) {
    trace = trace * 131 + a * 8 + b;
    return t->color[a] && t->color[a] == t->color[b];
}
static int rt_slot_same_fmt(const p_set_rt *t,int a,int b) {
    return t->cview[a].format == t->cview[b].format;
}
static void rt_dims(NSUInteger *w,NSUInteger *h) { *w=128; *h=64; trace++; }
OBJC
cat >>"$work/fixture.m" <<'OBJC'
#include "decisions.h"
void extra_test(void) {
    unsigned seed=987623;
    for (unsigned i=0; i<4096; i++) {
        seed=seed*1664525u+1013904223u;
        flags=seed;
        memset(&R,0,sizeof R);
        memset(&g_rp,0,sizeof g_rp);
        pass_target(&R.rt,seed%4+1,option(3));
        pass_target(&g_rp.rt_super,4,option(4));
        R.has_rt=option(6);
        g_pass.hd=option(9);
        g_enc=option(8)?&program:NULL;
        g_rp.rt_sub=option(11);
        g_rp.unused_dc=seed>>22;
        R.has_sc=1;
        int x=(int)(seed % 513)-260, y=(int)(seed>>24)-128;
        R.sc=(p_scissor){option(17) ? x : (int)seed,y,option(18) ? (int)(seed>>25) : (int)~seed,80};
        for (int k=0;k<R.rt.n;k++) {
            R.clear_c[k]=option(k);
            R.rt.cview[k].format=option(k+16);
            if (option(k+20)) R.rt.color[k]=option(k+24)?&textures[0]:NULL;
        }
        fs.rf.color_known=option(5);
        fs.rf.color_mask=(seed>>15)&15;
        S.rast_discard=(seed&0x70)==0;
        S.chmask.mask=seed;
        S.color.logic_op=NVN_LOGIC_OP_COPY;
        program.sh[1]=option(19)?&fs:NULL;
        program.sh[2]=option(13)?&vs:NULL;
        NvProg *pr=option(7)?&program:NULL;
        trace=splits=0;
        p_set_rt keep=R.rt;
        rt_sub_check(pr);
        assert(!memcmp(&keep,&R.rt,sizeof keep) && !g_samples_fb_left);
        uint32_t mask=missing(pr);
        int clear=conflict((uint8_t)(seed>>8));
        scissor_ok=0; scissor();
        printf("%u %u %u %u %d %d %d %d\n",i,trace,splits,mask,clear,scissor_ok,rt_has_depth(),lc_keeps(i%80));
    }
    memset(&g_rp,0,sizeof g_rp);
    program.sh[1]=&fs; program.sh[2]=NULL;
}
OBJC
# Wrap only the selected draw fragments with their original local names.
decisions() {
    awk '
        /^extern const char \*feo_scan_extra\(/ || /^static void rt_sub_check\(/ ||
        /^static int lc_keeps\(/ || /^static int rt_has_depth\(/ { fn=1 }
        fn { print; if (/^}/ || /^static int rt_has_depth\(.*}/ || /^extern/) fn=0; next }
        /^extern int feo_scan_/ || /^extern uint32_t feo_scan_load/ || /^extern int lc_keeps\(/ {print}
        /^                int conflict = 0;$/ { conflict=1; print "static int conflict(uint8_t new_omit) {" }
        conflict && /^                if \(conflict\)/ { conflict=0; print "return conflict; }"; next }
        conflict { print }
        /if \(feo_scan_conflict\(new_omit/ {print "static int conflict(uint8_t new_omit) { return feo_scan_conflict(new_omit,R.clear_c); }"}
        /^        uint32_t udc_chk = g_rp.unused_dc;/ || /^        uint32_t need = feo_scan_load/ {mask=1; print "static uint32_t missing(NvProg *pr) {"}
        mask && /if \(need\) {/ { mask=0; print "return need; }"; next }
        mask { print }
        /^    if \(R.has_sc && !g_enc && !S.rast_discard/ {sc=1; print "static int scissor_ok; static void scissor(void) {"}
        sc { print; if (/^    }$/) { sc=0; print "scissor_ok=1; }"; exit } }
    ' "$1" | sed 's/__bridge //g' >"$work/decisions.h"
}
sed -e "s|../metal_commands.rs|$PWD/native/metal_commands.rs|" \
    -e '/^fn main() {/a\
    unsafe extern "C" { fn extra_test(); } if std::env::args().nth(1).as_deref() != Some("--measure") { unsafe { extra_test(); } }
' native/checks/metal_pass.rs >"$work/scan.rs"
decisions "$nvn/nvn_mtl.m"
compile pin "$work/scan.rs"

# Benchmark the preceding Rust scanner against exactly the same command
# streams and CPU callbacks. PR 25 still used the PR 23 pass wrappers.
bench=0
if [ "${FEO_BENCH:-0}" = 1 ] && [ -z "${FEO_SANITIZER:-}" ]; then
    previous=3e81dbe9dbccf5e1189062ac26e403e167308f9b
    mkdir -p "$work/previous"
    for file in metal_commands.rs metal_pass.rs; do
        git show "$previous:native/$file" >"$work/previous/$file"
    done
    extract "$work/metal_driver_pr23/dm/gfx/nvn/nvn_mtl.m"
    sed "s|^#\[path = .*metal_commands.rs.*|#[path = \"$work/previous/metal_commands.rs\"]|" "$work/scan.rs" >"$work/previous/scan.rs"
    compile pr25 "$work/previous/scan.rs"
    cmp "$work/pin.out" "$work/pr25.out"
    bench=1
fi

# Provide addresses for the fixture's macros and use the earlier CPU vertex
# accessors for the independent first-draw check. Renderer objects in this
# fixture are plain C structs, so bridge casts for those objects are omitted.
cat >"$work/scan.h" <<'OBJC'
#define OPTION(f) static int (f)(void) { return f(); }
OPTION(rtc_on) OPTION(unb_on) OPTION(rtsub_on) OPTION(rt_sub_depth_on)
OPTION(ubd_on) OPTION(fb_mode) OPTION(rt_texu_on)
static int (rt_prefix)(const p_set_rt *x, const p_set_rt *y) { return rt_prefix(x,y); }
static int (rt_ncolor)(const p_set_rt *x) { return rt_ncolor(x); }
static int (rt_dup_slot)(const p_set_rt *x, int k) { return rt_dup_slot(x,k); }
static void (tex_lsize)(const tex_t *t, unsigned l, uint32_t *w, uint32_t *h, uint32_t *d) { tex_lsize(t,l,w,h,d); }
static int (nvn_fmt_to_mtl)(int f, uint32_t *p, uint8_t *d) { return nvn_fmt_to_mtl(f,p,d); }
static int (tex_storage_overlap)(const tex_t *a, const tex_t *b) { return tex_storage_overlap(a,b); }
static int (lc_overlaps_tex)(const tex_t *t) { return lc_overlaps_tex(t); }
static int (prog_swrites)(NvProg *p) { return prog_swrites(p); }
#define feo_m7_exec_uniform fd_read_ubo_f32
#define feo_m7_exec_decode fd_decode_vattr_f4
#define feo_m7_exec_vertex_size pass_vertex_bytes
#define feo_m7_exec_vertices pass_vertices
OBJC
awk '/^static const uint8_t \*g_exec_next;/ { emit=1 }
    /^static void vis_need_scan\(/ { emit=0 }
    /^static int fd_decode_vattr_f4\(/ { emit=1 }
    /^typedef struct \{ feo_pass_extent size;/ { exit }
    emit { print }' "$work/metal_driver_pr23/dm/gfx/nvn/nvn_mtl.m" >>"$work/scan.h"
awk '
    /^static inline int rpa_tri_prim\(int prim\) \{/ { emit = 1 }
    /^#include "nvn_accel.inc"/ { exit }
    emit { print }
' "$work/metal_driver/dm/gfx/nvn/nvn_mtl.m" | sed 's/__bridge //g' >>"$work/scan.h"
decisions "$work/metal_driver/dm/gfx/nvn/nvn_mtl.m"
printf '#[path = "%s/native/metal_next_compute.rs"] mod scan;\n' "$PWD" >>"$work/scan.rs"
compile rust "$work/scan.rs"
nm -uj "$work/rust.o" >"$work/imports"
grep -qx '_lc_keeps' "$work/imports"
for name in area conflict depth empty extra has_depth load unused; do grep -qx "_feo_scan_$name" "$work/imports"; done
cmp "$work/pin.out" "$work/rust.out"
echo "Metal replay scanner matched $(wc -l <"$work/rust.out" | tr -d ' ') synthetic scenarios"
if [ "$bench" = 1 ]; then
    rustc --edition 2024 -O -Dwarnings native/checks/metal_pass_bench.rs -o "$work/bench"
    mv "$work/rust" "$work/port"
    "$work/bench" "$work" port pr25 pin
fi
