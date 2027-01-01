#!/bin/sh
# Compare profile and live shader-map handling against the pinned ObjC driver.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m8-fx.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
# Expose the driver's inputs as parameters. Keep the Foundation lookups and
# matching loops intact so the reference and Rust use exactly the same NSSet.
sed -n '
    /^static int up_mfx_key_count(void) {/,/^}/p
    /^static int up_mfx_named(NvShader \*cs) {/,/^}/p
' engine/dm/gfx/nvn/nvn_mtl.m | sed '
    s/^static int up_mfx_key_count(void)/int pinned_count(const char *list, NSSet *g_up_keys)/
    s/^static int up_mfx_named(NvShader \*cs)/int pinned_named(const char *list, NSSet *g_up_keys, const char *key)/
    s/DM_GAME_UPSCALER_KEYS/list/g
    s/cs->key/key/g
' > "$work/keys.m"
check() {
    sanitizer=$1; shift
    "$cc" -O2 -mcpu="$cpu" -Wall -Wextra -Werror -fobjc-arc -include Foundation/Foundation.h \
        $sanitizer -c "$work/keys.m" -o "$work/keys.o"
    rustc "$@" --edition=2024 -O -Ctarget-cpu="$cpu" -Coverflow-checks=yes -Dwarnings --test \
        native/checks/metal_m8_fx.rs -Clink-arg="$work/keys.o" -lframework=Foundation \
        -lframework=CoreFoundation -o "$work/check"
    "$work/check"
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        rt=$("$cc" --print-resource-dir)/lib/darwin
        check -fsanitize=address,undefined -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
        check "" +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
