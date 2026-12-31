#!/bin/sh
# Compare the pinned content view and delegates with the Rust implementations.
# Foundation only. View, event, screen, layer and application are test doubles.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-view.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
# Capture the queued blocks and delays without terminating any app, changing
# a signal stack, sleeping for the timeout, or running the main event loop.
sed -e 's/CFRunLoopPerformBlock/testPerformBlock/g' -e 's/dispatch_after_f/test_after_f/g' \
    -e 's/dispatch_time(/test_time(/g' -e 's/sigaltstack(/test_stack(/g' \
    -e 's/\([^_a-zA-Z]\)pause(/\1test_pause(/g' native/front_view.rs > "$work/view.rs"
{
    echo '#[path="native/metal_library.rs"] pub mod metal_library;'
    echo '#[path="native/present.rs"] mod present;'
    echo "#[path=\"$work/view.rs\"] mod front_view;"
    cat native/checks/front_view.rs
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/view.a"
sed -n '/^static _Atomic double g_picture_aspect =/,/^\/\/ Metal reads MTL_HUD_ENABLED/p' \
    "$host/front_mac.m" > "$work/reference.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/view.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/front_view.m "$@" \
        -framework Foundation -framework CoreGraphics -Wl,-dead_strip -o "$work/$side"
    for mode in 0 1 2 3; do
        "$work/$side" "$mode" >> "$work/$side.out"
    done
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Front view matched 256 synthetic sessions, fullscreen failure, quit timeout, unlock and guest trampoline'
