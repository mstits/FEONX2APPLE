#!/bin/sh
# Compare every fan, indirect draw and query selector against the pin.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-encode.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
. native/checks/vk_encode_common.sh
cp native/vk_fan.rs native/vk_sync.rs "$work"
echo 'mod vk_sync;' >>"$work/modules.rs"
cp native/checks/vk_encode_fan.rs "$work/lib.rs"

sed -n '/^typedef struct { char kind;/,/^enum { ST_VERT/p
        /^struct VkDeviceMemory_T /p
        /^struct VkBuffer_T /p
        /^struct VkQueryPool_T /p
        /^#define MAXB /,/^static int ab_init(/{ /^static int ab_init(/!p; }
        /^enum { C_BRP = 1/,/^typedef struct .* chdr;/p
        /^typedef struct .* c_pipe;/p
        /^typedef struct .* c_ib;/p
        /^typedef struct .* c_eds;/p
        /^typedef struct .* c_drawi*;/p
        /^typedef struct .* c_drawind;/p
        /^typedef struct .* c_qcopy;/p
        /^enum { QW_OCC /,/^} rs_t;/p' "$original" >"$work/types.inc"

case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=address,undefined -fno-sanitize-recover=all" ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile_rust() {
    rustc "$@" --edition=2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings \
        --crate-type=staticlib "$work/lib.rs" -o "$work/encode.a"
}

run() {
    name=$1; shift
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include -Iengine/dm/gfx/nvn $san \
        "$work/$name.m" "$@" -framework Foundation -Wl,-dead_strip -o "$work/$name"
    "$work/$name" >"$work/$name.bin"
}
# The existing recorder logs every RED1. Restore the host's per-site once
# semantics before comparing it against the Rust diagnostics.
sed 's/^#define RED1.*/#define RED1(...) do { static int once; if (!once) { once=1; trace_word(0xdead); } } while (0)/' \
    native/checks/vk_fan.m >"$work/pinned.m"
sed -n '/^\/\/ ---------- Triangle fans/,/^static uint32_t mip_dim(/{ /^static uint32_t mip_dim(/!p; }' "$original" >"$work/fan.inc"
run pinned

# Expose the recorder's callbacks and use the Rust queue and cache entry points.
sed 's/^static //
     s/ mem_buf(/ feo_vk_mem_buf(/
     s/ pre_draw(/ feo_vk_pre_draw(/
     s/g_fan_tris = 0;/reset_fan();/' "$work/pinned.m" >"$work/encoded.m"
cat >"$work/fan.inc" <<'ABI'
void reset_fan(void);
void fan_prepare(rs_t *, const chdr *);
void fan_indexed(rs_t *, const c_drawi *);
void fan_indirect(rs_t *, const c_drawind *);
void copy_queries(rs_t *, const c_qcopy *);
ABI
compile_rust
run encoded "$work/encode.a"
test -s "$work/pinned.bin"
cmp "$work/pinned.bin" "$work/encoded.bin"
if [ -n "$san" ]; then
    # Apple Clang and nightly Rust require different ASan runtimes.
    san=
    compile_rust +nightly -Zsanitizer=address -Coverflow-checks=yes
    rt=$(rustc +nightly --print target-libdir)
    run encoded "$work/encode.a" "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
    cmp "$work/pinned.bin" "$work/encoded.bin"
fi
echo 'Vulkan Metal encoder matched recorded fan batches, indirect draws and query copies in 512 pinned rounds'
