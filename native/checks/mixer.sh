#!/bin/sh
# Isolated audren:u fixtures. Upstream substitutes the session and device APIs.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host="$work/dm/host"
cpu=${FEO_CPU:-native}
mkdir -p "$work/dm"
rsync -a --exclude=gen --exclude=build --exclude=dmhost --exclude='*.dSYM' engine/dm/host "$work/dm/"
lib="$work/libmixer.a"
# Optional full instrumentation, with a matching LLVM clang on PATH.
set --
san=
case "${FEO_SANITIZER:-}" in
    "") ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" --crate-type=staticlib native/mixer.rs -o "$lib"

fixture() {
    prefix=$1
    shift
    if [ -n "$san" ]; then
        # Share the Rust executable's sanitizer runtime across both fixtures.
        rt="$(rustc +nightly --print target-libdir)"
        set -- "$@" "$san" -fno-sanitize-link-runtime "$rt/librustc-nightly_rt.asan.dylib"
    fi
    # Keep the original bodies and expose the two frame entry points.
    sed -i '' -e '/^static void sv_render(/s/^static //' \
        -e '/^static void sv_to_48k(/s/^static //' "$host/hle_audren_sv.c"
    clang -O2 -Wall -Werror -Wno-unused-function -mcpu="$cpu" -I"$host" -dynamiclib \
        -Dsv_render="${prefix}_render" -Dsv_to_48k="${prefix}_convert" -Wl,-dead_strip \
        -Wl,-exported_symbol,_"$prefix"_render,-exported_symbol,_"$prefix"_convert \
        -Xclang -fdump-record-layouts "$host/tests/t_audren_sv.c" "$@" \
        -o "$work/$prefix.dylib" > "$work/layout"
    grep -q 'sizeof=53744, align=8' "$work/layout"
    grep -q 'sizeof=464, align=8' "$work/layout"
    for field in '128 voice' '144 cr' '160 mix' '192 mb' '312 red' '320 up_pos' '336 frame' '408 played' '424 frac'; do
        grep -Eq "^[[:space:]]*${field% *} +[|].* ${field#* }$" "$work/layout"
    done
}
fixture original
install=${FEO_INSTALL:-"$PWD/target/release/feo-install"}
# The fixture exposes local symbols, so its changed digest must fail closed.
cp "$host/hle_audren_sv.c" "$work/modified.c"
if "$install" adapt mixer "$work" 2>"$work/pin-error"; then
    echo "Modified audren service was accepted" >&2
    exit 1
fi
cmp "$host/hle_audren_sv.c" "$work/modified.c"
cp engine/dm/host/hle_audren_sv.c "$host/"
"$install" adapt mixer "$work"
clang -O1 -g -Wall -Werror -Wno-unused-function -I"$host" -fsanitize=address,undefined \
    "$host/tests/t_audren_sv.c" "$lib" -o "$work/upstream"
"$work/upstream" > "$work/log" 2>&1 || { cat "$work/log" >&2; exit 1; }
tail -1 "$work/log"
fixture native "$lib"
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" native/checks/mixer.rs \
    -C link-arg="$work/original.dylib" -C link-arg="$work/native.dylib" -o "$work/trial"
"$work/trial" 2>"$work/log" || { tail -25 "$work/log" >&2; exit 1; }
