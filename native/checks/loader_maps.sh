#!/bin/sh
# Exercise the mapping layer in isolation. All bytes are synthetic data.
# No mapped code is called and no installed host is needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/loader_maps.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Give linkage to five private entry points in the pinned translation unit.
# The fixture calls the original function bodies, including the same TSD
# installer for both mapping layers. Rename only colliding public symbols.
sed -E 's/^static (void (create_keys|install_key_page|map_image|jit_layout_init|mod_span_init)\()/\1/' \
    engine/dm/host/loader.c | \
    "$cc" -x c -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Iengine/dm/host \
        -DDM_ARM32_IMPL -DDM_GAME_PROFILE_IMPL -DDM_LOG_IMPL \
        -Dg_mod=ref_mod -Dg_nmod=ref_nmod -Dg_key18=ref_key18 -Dg_keytls=ref_keytls \
        -Dg_keytlr=ref_keytlr -Dg_keygate=ref_keygate -Ddm_jit_layout_base=ref_jit_layout_base \
        -Ddm_jit_serve_dir=ref_jit_serve_dir -Ddm_mod_rtld_slot=ref_mod_rtld_slot \
        -c - -o "$work/check.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    -Clink-arg="$work/check.o" -Clink-arg=-Wl,-dead_strip \
    native/checks/loader_maps.rs -o "$work/check"
(
    cd "$work"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin ./check
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin DM_JIT_SERVE=. ./check
)
