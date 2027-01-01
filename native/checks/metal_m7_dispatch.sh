#!/bin/sh
# Compare reflection, format and cache decisions against the pinned driver.
# The tests use synthetic bindings, without opening a device or a guest file.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m7_dispatch.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
nvn=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
cat >"$work/reference.m" <<'OBJC'
#import <Metal/Metal.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
typedef struct { nvn_refl rf; uint32_t *cb_ext; uint32_t sb_ro; } NvShader;
static struct { p_bind_buf ubo[6][16], ssbo[6][16]; } S;
int nvn_sparse_alias(uint64_t lo, uint64_t hi) { return lo < 0x8800 && hi > 0x8000; }
OBJC
sed -n '/^typedef struct { uint64_t lo, hi; int write; } geo_range;/,/^}$/p' "$nvn/nvn_geometry.inc" >>"$work/reference.m"
awk '
    /^static inline uint64_t cb_len\(/ || /^static int small_working_set\(/ || /^enum .*PSO_CACHE_CAP_DEFAULT/ { print }
    /^static size_t mtl_pf_bytes\(.*\{/ || /^static int bc_block_bytes\(.*\{/ ||
    /^static size_t mtl_pf_block_bytes\(.*\{/ || /^static int fmt_int_or_ds\(.*\{/ ||
    /^static uint32_t pso_cache_cap_for\(/ || /^static geo_access cs_access_of\(/ { emit = 1 }
    emit { print }
    /^}$/ { emit=0 }
' "$nvn/nvn_mtl.m" | sed -e 's/^static size_t mtl_pf_bytes(/size_t mtl_pf_bytes(/' \
    -e 's/^static size_t mtl_pf_block_bytes(/size_t pin_block(/' \
    -e 's/^static int fmt_int_or_ds(/int pin_integer(/' \
    -e 's/^static uint32_t pso_cache_cap_for(/uint32_t pin_cap(/' >>"$work/reference.m"
cat >>"$work/reference.m" <<'OBJC'
int pin_access(nvn_rbind *b, int n, const p_bind_buf *u, const p_bind_buf *s,
               uint32_t *extent, uint32_t read_only, uint64_t ind, uint64_t out[64][3]) {
    NvShader shader = {.cb_ext = extent, .sb_ro = read_only};
    shader.rf.b = b; shader.rf.nb = n;
    memcpy(S.ubo[5], u, sizeof S.ubo[5]); memcpy(S.ssbo[5], s, sizeof S.ssbo[5]);
    geo_access a = cs_access_of(&shader, ind);
    for (int i = 0; i < a.n; ++i) {
        out[i][0] = a.r[i].lo; out[i][1] = a.r[i].hi; out[i][2] = a.r[i].write;
    }
    return a.unknown ? -1 : a.n;
}
OBJC
cat >"$work/driver.rs" <<RS
#[allow(dead_code)]
#[path="$PWD/native/layout.rs"] mod layout;
#[path="$PWD/native/formats.rs"] mod formats;
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/metal_m7_dispatch.rs"] mod dispatch;
RS
set --
sanitize=""
case ${FEO_SANITIZER:-} in
    "") ;;
    address) sanitize="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
xcrun clang -O2 -mcpu="$cpu" -Werror -I"$nvn" -I"$nvn/include" -Iengine/dm/host \
    $sanitize -c "$work/reference.m" -o "$work/reference.o"
rustc "$@" --edition 2024 --test -O -Ctarget-cpu="$cpu" -Dwarnings "$work/driver.rs" \
    -Clink-arg="$work/reference.o" -o "$work/check"
"$work/check"
