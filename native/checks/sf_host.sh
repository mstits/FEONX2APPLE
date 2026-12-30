#!/bin/sh
# Send identical synthetic HIPC messages through the actual Mach-O registrations.
set -eu
cd "$(dirname "$0")/../.."
host=$PWD/engine/dm/host
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
src=native/checks/sf_host.rs
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Keep the swforce array contiguous, as in the engine's registration.h.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address '-Zcrate-attr=cfg_attr(sf_native,feature(sanitize))'
        mkdir "$work/checks"
        src="$work/checks/sf_host.rs"
        cp native/checks/sf_host.rs "$src"
        cp native/force.rs native/service.rs "$work/"
        awk '/^#\[unsafe\(link_section/ { print "#[sanitize(address = \"off\")]" } {print}' \
            native/sf_host.rs > "$work/sf_host.rs"
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

awk -F '"' '/^HLE_FORCE\(/ { name=$2 }
    match($0,/h_(sf|cam|applet)_[A-Za-z0-9_]+,/) { print substr($0,RSTART+2,RLENGTH-3), name }
' "$host/hle_sf.c" > "$work/names"

for build in reference native; do
    "$cc" -O2 -mcpu="$cpu" $san -Wall -Werror -Wno-unused-function -I"$host" \
        "-Dcheck_$build" -x c -c - -o "$work/$build.o" <<'C'
#include "hle.h"
#ifdef check_reference
#include "hle_sf.c"
#endif
extern Result check_answer(sf_req *);
SF_SERVICE("fixture", check_answer);
C
    if [ "$build" = native ]; then
        set -- "$@" --cfg sf_native -Clink-arg=-Wl,-u,_feo_sf_services
    fi
    rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        "$src" -Clink-arg="$work/$build.o" -Clink-arg=-Wl,-dead_strip -o "$work/$build"
    for trace in 0 1; do
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_SF_TRACE="$trace" \
            "$work/$build" "$work/names" > "$work/$build.$trace.out" 2> "$work/$build.$trace.log" || {
                tail -20 "$work/$build.$trace.log" >&2; exit 1;
            }
    done
done
for trace in 0 1; do
    for suffix in out log; do
        cmp "$work/reference.$trace.$suffix" "$work/native.$trace.$suffix"
    done
done
# Exercise descriptor truncation on the checked decoder only. Reading past the
# message in the original implementation is not a valid reference for this case.
env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" \
    "$work/native" --truncated 2>"$work/rejected" || { tail -20 "$work/rejected" >&2; exit 1; }
echo 'Service sessions matched 200 mixed HIPC rounds with tracing off and on, including in-flight lifecycle checks'
