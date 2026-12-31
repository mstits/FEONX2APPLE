#!/bin/sh
# Foundation harness with geometry constants, no AppKit, browser or network.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
# For AddressSanitizer use clang matching Rust nightly, e.g. CC=clang-22.
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Preserve both bounding newlines of the verified script.
web_shim=$(sed -n '/^static NSString \*const SHIM = @R"JS(/,/^)JS";/{
    s/^static NSString \*const SHIM = @R"JS(//
    s/^)JS";$/@/
    p
}' "$host/web_apple.m")
test -n "$web_shim"
export FEO_WEB_SHIM="${web_shim%@}"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
{
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/web_apple.rs"] mod web_apple;'
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/web.a"
# The doubles provide all framework surface except Foundation. Keep the
# upstream implementation intact from its first host declaration onward.
sed -n '/^void front_web_attach(/,$p' "$host/web_apple.m" > "$work/reference.h"
{
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/web_apple.rs"] mod web_apple;'
    echo '#[path="native/force.rs"] mod force;'
    echo '#[path="native/web_applet.rs"] mod web_applet;'
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/generation.a"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -I"$host" \
    -c "$host/hle_bigstack.c" -o "$work/big.o"
for side in reference rust generation; do
    if [ "$side" = reference ]; then
        set -- -DREFERENCE
    elif [ "$side" = generation ]; then
        set -- -DWEB_GENERATION -Wno-unused-function "$work/big.o" "$work/generation.a"
    else
        set -- "$work/web.a"
    fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/web_apple.m "$@" \
        -framework Foundation -framework CoreFoundation -framework CoreGraphics -Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i HOME="$PWD" TMPDIR="$PWD" "$work/$side") \
        > "$work/$side.out" 2> "$work/$side.log" || { tail -20 "$work/$side.log"; exit 1; }
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Offline WebKit front end matched 256 mock page sessions, including resources, input, navigation and snapshots'
echo 'Offline WebKit session replacement passed 256 rounds with stale callbacks before main queue dispatch'
