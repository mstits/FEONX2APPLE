#!/bin/sh
# Exercise pinned and installed routines through the same typed Objective-C
# calls. Test doubles implement only CPU-visible buffer contents and uploads.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-late-pool.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
done
grep -q '^extern void \*feo_query_table(' "$stage/nvn_mtl.m"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

section() {
    sed -n '
    /^typedef struct { int ok, view_pkg;/,/^static treg_t \*g_treg;/p
    /^static MTLTextureType ttype(int target, int fallback) {/,/^}/p
    /^static int tex_reg_target_of(/p
    /^static int tex_reg_target(/p
    /^static void \*realloc_or_die(/,/^}/p
    /^enum { REG_LOG = /,/^static int reg_read(/{p;}
    /^static int reg_read(/,/^}/{ /^static int reg_read(/!p; }
    /^#define POOL_SNAPS /,/^\/\/ Whether a registered texture.s storage/p
    /^enum { POOL_FRAME_BYTES = /,/^static uint64_t g_walk_req;/p
    /^static int pool_budget_full(/,/^static uint64_t pool_seen_gpu(/{ /^static uint64_t pool_seen_gpu(/!p; }
    /^enum { STAND_LEVEL = /p
    /^typedef struct { unsigned l0, n;/,/^static int pool_first_log(/{ /^static int pool_first_log(/!p; }
    /^static int g_seen_todo_any;/,/^\/\/ The tables. spare buffers/p
    /^enum { POOL_SPARE_MAX = /,/^static id<MTLTexture> dummy_img_atomic(/{ /^static id<MTLTexture> dummy_img_atomic(/!p; }
    /^static size_t pool_spare_limit(/,/^static id<MTLBuffer> pool_patch_take(/{ /^static id<MTLBuffer> pool_patch_take(/!p; }
    /^\/\/ Fold shader reads from g_seen_buf/,/^\/\/ Memory pressure and small-device periodic sweep/p
    /^\/\/ A dynamic TXQ reads/,/^static uint64_t pool_walk(/{ /^static uint64_t pool_walk(/!p; }
    /^static inline int pool_table_len(int need, int cap) {/,/^}/p
    /^static uint32_t g_nua_bdirty;/,/^static void tu_tick(void) {/{ /^static void tu_tick(void) {/!p; }
    ' "$1/nvn_mtl.m" > "$work/body.inc"
    # The destination of each resolved Metal texture is recorded by ID.
    # Skip the unrelated timing output and real texture allocation.
    awk '
        /if \(g_stand_todo_n\) pool_stand_scan/ { print "    (void)forked;"; mute=1 }
        /written since the stand-in was made/ { mute=0; next }
        /void \*tv = NULL; uint64_t tr = tex_fast_rid/ { print "    observe(35, id_, 0, 0, 0);"; mute=1 }
        /if \(ret_trans && !q->trans_gen/ { mute=0; next }
        !mute { print }
    ' "$work/body.inc" > "$work/section.inc"
    sed -n '/^        #define POOL_ID(x)/,/^        for (uint64_t g = p->reg + 1;/{ /^        for (uint64_t g = p->reg + 1;/!p; }' "$1/nvn_mtl.m" > "$work/patch.inc"
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -Wno-unused-variable -Wno-unused-parameter -I"$nvn" -I"$nvn/include" -I"$work" \
        -DSIDE="$2" -DMockMetal="$2"Metal $san -c native/checks/metal_late_pool.m -o "$work/$2.o"
}
section "$nvn" reference
section "$stage" installed
cp native/metal_late_pool.rs "$work/check.rs"
cat >>"$work/check.rs" <<RS
#[path="$PWD/native/layout.rs"] mod layout;
#[path="$PWD/native/texture.rs"] mod texture;
#[path="$PWD/native/checks/metal_late_pool.rs"] mod trials;
fn main(){ trials::run(); }
RS
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    -Clink-arg="$work/reference.o" -Clink-arg="$work/installed.o" -lframework=Foundation \
    "$work/check.rs" -o "$work/check"
"$work/check"
