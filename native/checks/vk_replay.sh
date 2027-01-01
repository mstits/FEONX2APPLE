#!/bin/sh
# Replay real streams on CPU. The comparison runs the pinned state branches
# and the installed replay bridge, substituting a trace at the encoder boundary.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-replay.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
staged=$work/dm/gfx/vk/hle_vk.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

{
    cat <<'C'
#define VK_NO_PROTOTYPES
#import <Metal/Metal.h>
#include <vulkan/vulkan_core.h>
#include <stdatomic.h>
#include <assert.h>
#define RED1(...) ((void)0)
@class VkSamplerMetal;
typedef void desc_t;
typedef void shinfo;
typedef struct push_set push_set;
C
    sed -n '/^enum { ST_VERT/p
        /^enum { MAX_VIEWPORTS/p
        /^enum { K_COLOR/p
        /^typedef struct { VkFormat vk; MTLPixelFormat/p
        /^static int fmt_has_depth(/,/^static MTLClearColor fmt_clear_color(/p
        /^static MTLClearColor fmt_clear_color(/,/^}/ { /^static MTLClearColor fmt_clear_color(/!p; }
        /^struct VkBuffer_T {/p
        /^struct VkImage_T {/,/int swap; };/p
        /^struct VkQueryPool_T {/p
        /^#define FENCE_NONE /p
        /^struct VkEvent_T {/p
        /^#define MAXB /p
        /} lbind;/p
        /^struct VkDescriptorSetLayout_T {/p
        /^struct VkDescriptorSet_T {/p
        /^typedef struct { uint8_t slot, set;/,/} abuf_t;/p
        /^struct VkPipeline_T {/,/^};/p
        /^\/\/ VK_EXT_extended_dynamic_state: all twelve/,/^};/p
        /} recorded_set;/p
        /^struct VkCommandBuffer_T {/,/^};/p
        /^enum { C_BRP = 1,/,/} c_cleara;/p
        /^enum { QW_OCC = 0,/,/ replay_set;$/p
        /^static uint32_t umin(/p
        /^static uint32_t umax(/p
        /^static uint32_t mip_dim(/p
        /^static MTLPrimitiveType prim_of(/,/^}/p
        /^static int sets_state(/,/^}/p' "$original"
    cat <<'C'
typedef struct {
    id<MTLTexture> texture;
    NSUInteger level, slice, depthPlane, loadAction, storeAction;
    MTLClearColor clearColor;
    double clearDepth;
    NSUInteger clearStencil;
} attachment;
typedef struct { attachment colorAttachments[1], depthAttachment, stencilAttachment; } pass;
_Static_assert(sizeof(pass) == 288, "replay trace layout");
extern void trace_clear(const pass *);
extern int trace_encode(rs_t *, uint32_t);
extern MTLClearColor feo_vk_fmt_clear_color(const fmt_t *, const VkClearColorValue *);
void feo_vk_pipe_diagnostic(uint32_t kind, const uint8_t *key, uint32_t a, uint32_t b) {
    (void)kind; (void)key; (void)a; (void)b;
}
static uint64_t g_n_draw;
static id<MTLBuffer> mem_buf(VkDeviceMemory m) { (void)m; return nil; }
static int pre_draw(rs_t *s) { return trace_encode(s, s->cmd->op); }
static MTLPrimitiveType draw_prim(rs_t *s, int *fan) { *fan = s->dyn_fan; return s->dyn_prim; }
static void fan_arrays(rs_t *s, const c_draw *x) {
    assert((const void *)x == s->cmd + 1); trace_encode(s, 103);
}
static void fan_indexed(rs_t *s, const c_drawi *x) {
    assert((const void *)x == s->cmd + 1); trace_encode(s, 104);
}
extern void trace_special(uint32_t, uint32_t, uint32_t, int32_t, uint32_t, int);
#define tess_draw(s, ...) do { trace_encode(s, 101); trace_special(__VA_ARGS__); } while(0)
#define geom_draw(s, ...) do { trace_encode(s, 102); trace_special(__VA_ARGS__); } while(0)
static void finish_rp(rs_t *s) { trace_encode(s, 0); s->held = 0; }
static void end_rp(rs_t *s, int last) { (void)s; (void)last; }
static void end_blit(rs_t *s) { (void)s; }
static void end_comp(rs_t *s) { (void)s; }
static void split_for_transfer(rs_t *s) { (void)s; }
C
    # The reference retains its own loop, pass boundaries, state changes
    # and clear selection. Route unrelated Metal commands to the same sink.
    awk '
        /^static void clear_replayed_pushes\(/ {inside=keep=1}
        !inside {next}
        /^            case C_/ {
            keep = $2 ~ /^C_(PIPE|SETS|DYN|EV|EXEC|DRAW|DRAWI|VB|VPC|SCC|EDS|IB|VP|SC|PUSH|QRESET|STENCIL|CLEARI|QEND):$/
        }
        /^            default:/ {
            print "            default: if (!trace_encode(s, h->op)) o = cb->n; break;"
            keep=1; next
        }
        keep {print}
        /^    s->cmd = prev_cmd;/ {print "}"; exit}
    ' "$original" | sed 's/replay_ops/reference_replay/g; s/static void reference_replay/void reference_replay/'
    sed -n '/^#define REPLAY_AT(/,/^int feo_vk_replay_encode(/p
        /^int feo_vk_replay_encode(/,/^    switch (h->op) {/ { /^int feo_vk_replay_encode(/!p; }
        /^        case C_CLEARI: {$/,/^        default: LOG(/{ /^        default:/!p; }' "$staged"
    cat <<'C'
        default: return trace_encode(s, h->op);
    }
    return 1;
}
void installed_replay(rs_t *s, VkCommandBuffer cb) { replay_ops(s, cb); }
C
} | sed -E '
    s/MTLRenderPassDescriptor \*d = \[MTLRenderPassDescriptor renderPassDescriptor\];/pass d = {0};/
    s/MTLRenderPass(Color|Depth|Stencil)AttachmentDescriptor \*a = d\./attachment *a = \&d./
    s/a\.(texture|level|slice|depthPlane|loadAction|storeAction|clearColor|clearDepth|clearStencil)/a->\1/g
    s/\[\[s->cb renderCommandEncoderWithDescriptor:d\] endEncoding\];/(void)s; trace_clear(\&d);/
' >"$work/replay.m"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Set CC to Clang matching Rust nightly (e.g. LLVM 22).
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror $san \
    -Iengine/dm/third_party/vulkan-headers/include -c "$work/replay.m" -o "$work/replay.o"
rustc "$@" --edition 2024 -Dwarnings -O -Ctarget-cpu="$cpu" -Cpanic=abort \
    native/checks/vk_replay.rs -Clink-arg="$work/replay.o" -lobjc -o "$work/check"
"$work/check"
