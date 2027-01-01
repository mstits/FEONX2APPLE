#!/bin/sh
# Compare private CPU decision paths with the pinned replay code. No Metal
# device or live game descriptors are required. Record generated blit calls.
# Pass --metal for the separate hardware readback test.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m7_alias.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
nvn=engine/dm/gfx/nvn
pin="$nvn/nvn_mtl.m"
cpu=${FEO_CPU:-native}
mode=${1:-}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# These functions only test for a non-nil Metal texture. Substitute the
# storage token and record the real publication order before each flush.
sed -n '
    /^enum { BCP_PEND =/,/^static struct .* g_bcp_pend\[/p
    /^enum { UA_PEND =/,/^static ua_pend_ent g_ua_pend\[/p
    /^static void bcp_wrote(.*) {/,/^}/p
    /^static void bcp_flush(void) {/,/^}/p
    /^static void ua_pend_add(.*) {/,/^}/p
    /^static void ua_flush(.*) {/,/^}/p
' "$pin" | sed 's/id<MTLTexture>/void */g' > "$work/pending.h"
sed -n '/^static void ua_prepare_stage(.*) {/,/^}/p' "$pin" > "$work/stage.h"
sed -n '/^static void ua_prepare_bindless(.*) {/,/^}/p' "$pin" |
    sed -n '/^            int hit_tex =/p; /^            int hit_img =/p' > "$work/mask.h"

awk -v dir="$work/" '
    /^static void bcp_after_to\(.*\) {/ {after=1}
    after && /^    NSUInteger bx =/ {clip=1}
    clip && /^    bcp_geo g;/ {after=clip=0}
    clip {print > (dir "clip.h")}
    /^static int bc_alias_copy\(/ {alias=1}
    alias && /^    int nz =/ {raw=1}
    raw && /^    if \(!g_bcp_idx.n/ {raw=alias=0}
    raw {print > (dir "plain.h")}
    /^static id<MTLTexture> copy_t2t_enc\(/ {copy=1}
    copy && /^        uint32_t dw =/ {drop=1}
    drop && /^            int dropped =/ {drop=0}
    drop {print > (dir "overwrite.h")}
    copy && /^    if \(s3 && d3\)/ {blit=1}
    blit && /^    return d_base;/ {exit}
    blit {print > (dir "blit.h")}
' "$pin" > /dev/null
cat > "$work/fixture.c" <<'C'
#include <sys/param.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
static int g_nua_pend, g_nbcp;
static struct { int n; } g_bcp_idx = {1};
static uint64_t g_stat_draw, g_ua_rp_draws, g_ua_rp_bar;
static uint64_t *events;
static void publish(const tex_t *t, int clear, int zero, uint64_t bar) {
    *events++ = t->serial; *events++ = (uintptr_t)t->mem;
    *events++ = clear; *events++ = zero; *events++ = bar;
}
#define RED_ONCE(...) ((void)0)
#define bcp_kind(t) 1
#define ua_kind(t) 1
#define bcp_on() 1
#define bcp_before(t,m,o) (*(o)=*(t),1)
#define bcp_have(t) ((t)->mem)
#define bcp_after_to(t,o,level,first,r) publish(t,0,0,level)
#define ua_note_write_ex(t,m,c,z,b) publish(t,c,z,b)
#include "pending.h"

int pin_selected(uint8_t bmask, int dpf, int tex_seen, int image) {
    tex_t t={.d.flags=image?NVN_TEXTURE_FLAGS_IMAGE:0};
    const tex_t *rt=&t;
    #include "mask.h"
    return hit_tex || hit_img;
}

void pin_write(const tex_t *t, unsigned flags, unsigned level, uint64_t bar) {
    ua_pend_add(t,t->mem,flags&1,flags&2,flags&4,bar);
    bcp_wrote(t,t->mem,level);
}
size_t pin_flush(int pass, uint64_t draws, uint64_t start, uint64_t *out) {
    events=out; g_stat_draw=draws; g_ua_rp_bar=start;
    ua_flush(pass); bcp_flush();
    return events-out;
}

typedef size_t NSUInteger;
enum { BCP_WHOLE = 1<<30, MTLTextureType2D = 2 };
#define bcp_slices(m,o) layers
void pin_clip(const NVNcopyRegion *r, int to_bc, unsigned first, size_t layers, size_t *out) {
    #include "clip.h"
    if (first>=end) return;
    out[0]=bx; out[1]=by; out[2]=nx; out[3]=ny; out[4]=end-first;
}
int pin_plain(const p_copy_t2t *c) {
    #include "plain.h"
    return !(c->flags & ~NVN_COPY_FLAGS_ENGINE_2D_BIT);
}
#define nvn_fmt_bc(f) ((f)>=0x41 && (f)<=0x50)
#define tex_storage_overlap(s,d) 0
#define bcp_find(t,o) 0
void pin_overwrite(const p_copy_t2t *c, unsigned sl, unsigned dl, unsigned dz0, unsigned *out) {
    #include "overwrite.h"
        out[0]=1; out[1]=z0; out[2]=z0+nz; out[3]=copies_stencil;
    }
}
typedef struct { size_t x,y,z; } Triple;
#define MTLOriginMake(x,y,z) ((Triple){x,y,z})
#define MTLSizeMake(x,y,z) ((Triple){x,y,z})
#define enc_b_copy_texture(b,s,ss,sl,a,e,d,ds,dl,t) capture(a,t,e,ss,ds)
static void capture(Triple from, Triple to, Triple extent, size_t ss, size_t ds) {
    memcpy(events,&from,24); memcpy(events+3,&to,24); memcpy(events+6,&extent,24);
    events[9]=ss; events[10]=ds; events+=11;
}
size_t pin_blits(const p_copy_t2t *c, unsigned sz0, unsigned dz0, int s3, int d3, uint64_t *out) {
    events=out;
    int nz=c->sr.depth?c->sr.depth:1;
    #include "blit.h"
    return events-out;
}

typedef struct { nvn_refl rf; } NvShader;
static struct { const uint64_t *tex[6]; const p_bind_buf *ubo[6]; } S;
static int sh_tex_list(NvShader *sh, const uint8_t **p) {
    static uint8_t index; *p=&index; return 1;
}
extern uint64_t bound_tex(int,int), bound_img(int,int), bound_handle(uint64_t), c2_handle(int,unsigned);
extern int bound_tex_id(uint64_t), ubo_tex_id(uint32_t), ubo_read(int,int,int,size_t,void *);
extern uint32_t ubo_bind_handle(int,const nvn_rbind *), ubo_handle(int,int,int), push_handle(int,int);
static void ua_push_tid(int id, int *ids, int *n, int cap, tex_t *hits, int *nh, int max) {
    if (id>=0) ids[(*n)++]=id;
}
#include "stage.h"
int pin_handles(nvn_rbind *b, int stage, const uint64_t *tex, const p_bind_buf *ubo, int *out, uint8_t *mask) {
    S.tex[stage]=tex; S.ubo[stage]=ubo;
    NvShader shader = {.rf.b=b};
    int n=0;
    ua_prepare_stage(&shader, stage, out, &n, 8192, NULL, NULL, 0, mask);
    return n;
}
C
"${CC:-clang}" -O2 -Wall -Werror -mcpu="$cpu" -I"$nvn" -I"$nvn/include" $san -c "$work/fixture.c" -o "$work/reference.o"

# Include the checks inside the replay module so its private CPU helpers
# retain the exact production visibility and no test ABI is exported.
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
{
    for mod in formats layout metal_helpers metal_library; do
        echo "#[allow(dead_code)] #[path=\"$PWD/native/$mod.rs\"] mod $mod;"
    done
    echo 'mod replay {'
    cat native/metal_m7_alias.rs
    echo "#[path=\"$PWD/native/checks/metal_m7_alias.rs\"] pub mod checks;"
    echo '} fn main() { replay::checks::run(); }'
} > "$work/check.rs"
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/reference.o" "$work/check.rs" -o "$work/check"
"$work/check" "$mode"
