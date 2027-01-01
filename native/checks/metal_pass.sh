#!/bin/sh
# Exercise the complete pinned and adapted pass routines. Rust supplies the
# records and geometry. CPU objects provide Metal property reads only.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_pass.XXXXXXXX")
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
        /^static const uint8_t \*g_exec_next;/ { emit = 1 }
        /^static void vis_need_scan\(/ { emit = 0 }
        /^static int draw_binding_op\(/ { emit = 1 }
        /^static int fd_read_ubo_f32\(/ { emit = 0 }
        /^static int fd_decode_vattr_f4\(/ { emit = 1 }
        /^#include "nvn_accel.inc"/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/scan.h"
}

# Declare only the surrounding renderer state and mock the callbacks
# outside the port. No GPU creation, command encoding or guest addresses.
cat > "$work/fixture.m" <<'OBJC'
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include "nvn_obj.h"
#include "nvn_refl.h"

@interface PassTexture : NSObject
@property NSUInteger width, height, sampleCount, textureType, pixelFormat, level;
@property const uint8_t *contents;
@end
@implementation PassTexture
- (id)texture { return self; }
@end
@interface PassDescriptor : NSObject
@property (strong) NSArray *colorAttachments;
@property (strong) PassTexture *depthAttachment;
@end
@implementation PassDescriptor
@end

#undef nil
#define nil NULL
enum { UBQ_MAX = 4096, PROG_ST_MESH = 64, PROG_ST_UNKNOWN = 128 };
typedef struct { nvn_refl rf; int depth_zero, fn, has_mem_w; uint32_t sb_ro, has_mem_w_sbro; } NvShader;
typedef struct { NvShader *sh[5]; int stages; } NvProg;
static NvShader vs, fs;
static NvProg program = {.sh={&vs,&fs}, .stages=3}, *g_fd_pr = &program, *g_geo_program;
static prog_t prog = {.serial=1};
static tex_t textures[4];
static PassTexture *texture;
static PassDescriptor *descriptor;
static p_draw *g_fd_dw;
static p_draw_idx *g_fd_di;
static struct { int on; } g_wl, g_mtk, g_geo_mesh, g_pvm;
static struct { int fsp_pass, sm_pass, rt_sub, sm_lo, sm_hi; p_set_rt rt_super; } g_rp;
static struct { p_set_rt rt; int has_sc; p_scissor sc; } R;
static struct {
    const prog_t *prog, *bst[5]; poly_st poly; ds_st ds; chmask_st chmask; color_st color;
    p_depth_bounds dbnd; ms_st ms; p_prim_restart restart; int tf_on, rast_discard, depth_clamp, has_vp, nattr;
    float vp[1][4], dr[2]; uint8_t vp_sw[1][4]; va_st attr[32]; vs_st stream[16]; NVNbufferRange vbuf[16];
} S;
static int g_nbcrt, g_sbw_over, g_fb_n, g_draw_seq=1, g_fb_early_seq, g_fb_learn_seq;
static int g_nlc, g_samples_fb_left, g_rc_skip, g_queue_origin_ll;
static const char *g_rt_diff;
static uint32_t flags, callbacks;
static const uint8_t *indices;
static float uniform_value;
#define option(bit) ((flags >> (bit)) & 1)
#define rtc_on() option(0)
#define unb_on() option(1)
#define rtsub_on() option(2)
#define rt_sub_depth_on() option(3)
#define ubd_on() option(4)
#define fb_mode() option(5)
#define rt_texu_on() option(6)
#define prog_swrites(p) ((flags >> 7) & 3)
#define vp_origin_ll() option(9)
#define gfx_stage_bits(s) ((s) & 31)
#define prog_get(p) (&program)
#define serial_get(s) ((s)==1 ? &program : NULL)
#define rt_ncolor(r) ((r)->n)
#define rt_dup_slot(r,k) 0
#define nvn_fmt_bc(f) 0
#define fmt_depth(f) 0
#define tex_lsize(t,l,w,h,d) do { *(w)=128; *(h)=128; } while (0)
#define nvn_fmt_to_mtl(n,p,d) ((void)(n), *(p)=MTLPixelFormatDepth32Float, 1)
#define tex_storage_overlap(d,t) 0
#define lc_overlaps_tex(t) 0
#define draw_samples_rt(p) option(10)
#define csh_has(q) option(11)
#define atest_on() 0
#define lop_on() 0
#define vattr_bytes(f) ((f)==0x2e ? 16 : 0)
#define vconv_ncomp(f) 0
#define vconv_i2f(f,b,s) ((void)(b),(void)(s),0)
#define vconv_elem(f,p,o) abort()
#define nvn_sparse_read_alias(lo,hi) option(13)
#define pend_hits(lo,n) 0
#define sbw_hits(lo,hi) 0
#define hw_sub_hits(lo,hi) 0
#define gw_live(lo,hi) 0
#define nvn_host_readable(lo,n) 1
#define mip_extent(w,l) ((w) >> (l))
static const uint8_t *index_cpu_view(const p_draw_idx *d) { return option(12) ? NULL : indices; }
static int dispatch_empty(const p_dispatch *p) { return !p->ind && (!p->x || !p->y || !p->z); }
static int rt_leads(const p_set_rt *x, const p_set_rt *y) {
    g_rt_diff = "checked";
    callbacks++;
    return y->n <= x->n && (!y->depth || x->depth == y->depth) && !memcmp(x->color,y->color,y->n * sizeof(void *));
}
#define rt_prefix(x,y) rt_leads(x,y)
static int rt_same(const p_set_rt *x, const p_set_rt *y) {
    return x->n == y->n && x->depth == y->depth && rt_leads(x,y);
}
static int sm_rt_slice(const p_set_rt *x, const p_set_rt *y, int *sl) { *sl = y->n; return x->depth == y->depth; }
static int fd_read_ubo_f32(int reg, uint16_t off, float *out) {
    callbacks++;
    *out=uniform_value;
    return reg == 1 && off == 4 && !option(14);
}
static int mtl_addr(uint64_t addr, uint64_t n, void **obj, uint64_t *off) {
    callbacks++;
    *obj=(__bridge void *)texture; *off=addr-0x1000;
    return *off<=96 && n<=96-*off;
}
#include "scan.h"

const prog_t *pass_program(void) { return &prog; }
void pass_target(p_set_rt *r, int n, int depth) {
    r->n=n;
    for (int i=0; i<n; i++) r->color[i]=&textures[i];
    if (depth) r->depth=&textures[3];
}

void pass_test(const uint32_t *p, const float *vertices, const uint8_t *ib, nvn_pos_expr *expr,
               nvn_rbind *binding, const uint8_t *commands, const uint64_t *rest, uint64_t *out) {
    if (!descriptor) {
        texture=[PassTexture new]; descriptor=[PassDescriptor new];
        descriptor.colorAttachments=@[texture,texture,texture];
        textures[3].magic=MAGIC('T','E','X',0); textures[3].serial=1;
    }
    memset(&S,0,sizeof S); memset(&R,0,sizeof R); memset(&vs,0,sizeof vs); memset(&fs,0,sizeof fs);
    flags=p[0]; callbacks=0; indices=ib;
    g_exec_next=commands; g_rt_diff=NULL; g_ret_n=p[1]?9:0; mtl_exec_rest(rest,rest?1:0);
    pass_target(&R.rt,3,0); S.prog=&prog; S.bst[0]=S.bst[1]=&prog;
    g_rp.sm_pass=option(15); g_rp.sm_hi=2; g_rp.fsp_pass=option(16); g_wl.on=option(17);
    S.poly.mode=NVN_POLYGON_MODE_FILL; S.poly.front=option(18); S.poly.cull=p[2];
    g_queue_origin_ll=option(19); S.depth_clamp=option(20);
    S.has_vp=option(21); R.has_sc=option(22);
    memcpy(S.vp[0],p+3,16); memcpy(&R.sc,p+7,16); memcpy(S.vp_sw[0],p+11,4);
    S.color.blend_en=p[12]; S.color.logic_op=p[13]; S.chmask.mask=p[14];
    S.ds.dt=option(23); S.ds.dw=option(24); S.ds.df=option(25)?3:NVN_DEPTH_FUNC_ALWAYS;
    S.ds.st=option(26); S.dbnd.on=option(27); S.rast_discard=option(28);
    S.nattr=1; S.attr[0].fmt=p[15]; S.stream[0].stride=16;
    S.vbuf[0]=(NVNbufferRange){0x1000,p[16]}; S.restart=(p_prim_restart){option(29),p[17]};
    vs.fn=fs.fn=1; vs.rf.pos_expr=expr; vs.rf.fs_tri=p[18]; vs.rf.fs_tri_z_ubo=p[19];
    vs.rf.fs_tri_z_slot=1; vs.rf.fs_tri_z_off=4; vs.rf.fs_tri_z_w=1.f;
    memcpy(&uniform_value,p+20,4); vs.depth_zero=option(30);
    fs.rf.color_known=option(31); fs.rf.color_mask=p[21]; fs.rf.omap_known=p[22]; fs.rf.omap=p[23];
    texture.width=texture.height=128; texture.contents=(const uint8_t *)vertices;
    texture.sampleCount=p[24]; texture.pixelFormat=p[25]; descriptor.depthAttachment=p[26]?texture:nil;
    p_draw d={.prim=p[27],.count=p[28],.instances=1,.first=p[29]};
    p_draw_idx di={.prim=p[27],.count=p[28],.instances=1,.base_vertex=p[29],.itype=p[30]};
    g_fd_dw=p[31]?NULL:&d; g_fd_di=p[31]?&di:NULL;
    NSUInteger w=0,h=0;
    out[0]=rpa_scan(128,128,&w,&h); out[1]=w; out[2]=h;
    p_set_rt super={0};
    out[3]=rt_depth_preattach_try(&super);
    out[4]=pass_unused_load_mask(p[32]);
    out[5]=pass_first_draw_cover_mask((MTL4RenderPassDescriptor *)descriptor,p[32]);
    out[6]=callbacks; out[7]=g_rt_diff!=NULL;
    fs.rf.b=binding; fs.rf.nb=1; fs.sb_ro=p[33];
    out[8]=sh_has_mem_write(&fs); out[9]=sh_splits_sub_rt(&fs,p[34],fb_mode(),rt_texu_on());
    out[10]=pass_draw_used_mask_shaders(&vs,&fs,&S.chmask,&S.color,&S.ds,&S.dbnd,S.rast_discard,p[32]);
}
OBJC

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Werror -Wno-ignored-attributes -Wno-unused-function -Wno-unused-variable \
        -fobjc-arc -I"$work" -I"$nvn" -I"$nvn/include" -c "$work/fixture.m" "$@"
}
extract "$nvn"
compile $san -o "$work/reference.o"
cp "$work/scan.h" "$work/original.h"
extract "$stage"
compile -o "$work/port.o"
nm -uj "$work/port.o" > "$work/imports"
for name in area far depth confirm unused split writes used cover; do
    grep -qx "_feo_pass_$name" "$work/imports"
done
for side in reference port; do
    # Each binary links only its compiler's own sanitizer runtime.
    if [ -n "$san" ]; then
        if [ "$side" = reference ]; then
            rt=$("${CC:-clang}" -print-resource-dir)/lib/darwin
            set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
        else
            set -- +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi
    fi
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" --cfg feo_host_msl \
        -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation native/checks/metal_pass.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo "Metal pass scans and first-draw coverage matched $(awk 'END {print NR}' "$work/port.out") synthetic scenarios"
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    set -- port reference
    # PR 21 already used the Rust command cursor. Combine that cursor with
    # the original pass code and verify the resulting file against the
    # measured PR 21 fixture before using it as a timing reference.
    cp "$work/scan.h" "$work/current.h"
    {
        awk '/^static int draw_binding_op\(/ {exit} {print}' "$work/current.h"
        sed -n '/^static int draw_binding_op(/,$p' "$work/original.h"
    } > "$work/scan.h"
    if [ "$(shasum -a 256 "$work/scan.h" | cut -d' ' -f1)" = f8393c4fc903395fe544ab858a707dd6a0e2d76afe9686cea86aedaf7823c0f7 ]; then
        compile -o "$work/pr21.o"
        rustc --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" --cfg feo_host_msl \
            -Clink-arg="$work/pr21.o" -lobjc -lframework=Foundation native/checks/metal_pass.rs -o "$work/pr21"
        set -- "$@" pr21
    else
        echo 'Skipping PR 21 timing because the command cursor has changed.' >&2
    fi
    # Both Rust scanners used the same pass shim. Verify it before
    # linking the historical sources to the current workload generator.
    shim=$(shasum -a 256 "$work/current.h" | cut -d' ' -f1)
    for pr in 22 23; do
        case "$pr" in
            22) previous=7d1fb298955a2e3d7774769559d276e0601a092f ;;
            23) previous=0ea386516401c8133a3998f03aca6c6aa2ff2a8f ;;
        esac
        if [ "$shim" != cff0ce9d4a24ba8945036fedddc8a3e45895d17d32841ec74e2bc989ae6c2f47 ] || \
            ! git cat-file -e "$previous:native/metal_pass.rs" 2>/dev/null; then
            echo "Skipping PR $pr timing because the fixture changed or the revision is unavailable." >&2
            continue
        fi
        mkdir -p "$work/native/checks"
        for file in metal_commands.rs metal_pass.rs; do
            git show "$previous:native/$file" > "$work/native/$file"
        done
        cp native/checks/metal_pass.rs "$work/native/checks/"
        rustc --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" --cfg feo_host_msl \
            -Clink-arg="$work/port.o" -lobjc -lframework=Foundation "$work/native/checks/metal_pass.rs" -o "$work/pr$pr"
        set -- "$@" "pr$pr"
    done
    for side in "$@"; do
        "$work/$side" > "$work/$side.out"
        cmp "$work/reference.out" "$work/$side.out"
    done
    rustc --edition 2024 -O -Dwarnings native/checks/metal_pass_bench.rs -o "$work/bench"
    "$work/bench" "$work" "$@"
fi
