#!/bin/sh
# Compare pinned SDK registrations and observed controller states on synthetic
# devices. Pin the host and guest clocks, mock all I/O and use fresh processes.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-hid.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host="$PWD/engine/dm/host"
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
src="$PWD/native"

# Expand overloads into typed pointers to the registered stack-switch shims.
sed '/^#include /d' "$host/hle_hid.c" |
    "$cc" -x c -E -P '-DHLE_FORCE(name,why,ret,cb,...)=FEO(cb,name,why,ret,(__VA_ARGS__))' - |
    perl -ne 'while(/FEO\(\w+,(?:"[^"]*" *)+,(?:"[^"]*" *)+,[^,]+,\([^)]*\)\)/g){print "$&\n"}' > "$work/entries.inc"
test "$(wc -l < "$work/entries.inc")" -eq 197
set --
san=
feature=
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        set -- +nightly -Zsanitizer=address
        san=-fsanitize=address
        feature='#![feature(sanitize)]'
        # Keep the swforce array dense, as registration.h does in C.
        for unit in hid hid_motion hid_extra hid_scripts; do
            sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src/$unit.rs" > "$work/$unit.rs"
        done
        src=$work
        ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings --crate-type=staticlib -Cpanic=abort -Ctarget-cpu="$cpu" -O - -o "$work/rust.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$PWD/native/input.rs"] mod input;
#[path="$src/hid.rs"] mod hid;
RS
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
fi
for side in reference rust; do
    if [ "$side" = reference ]; then
        set -- "$host/hle_hid.c"
    else
        set --
        if [ -n "$san" ]; then
            # Apple Clang and rustc nightly ship incompatible ASan runtimes.
            # Instrument the reference C and candidate Rust in their own processes.
            san=
            set -- "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
        fi
        set -- "$@" "$work/rust.a" -Wl,-u,_feo_hid_services \
            -Wl,-u,_feo_hid_motion_services -Wl,-u,_feo_hid_extra_services
    fi
    "$cc" $san -Wall -Werror -Wno-unused-function -mcpu="$cpu" -O2 \
        -I"$host" -I"$work" native/checks/hid.c "$host/hle_bigstack.c" "$@" \
        -Wl,-dead_strip -o "$work/$side"
    for mode in pad motion extra scripts timed ctl; do
        dir="$work/$side.$mode"
        mkdir "$dir"
        (cd "$dir" && env -i PATH=/usr/bin:/bin HOME="$dir" TMPDIR="$dir" \
            "$work/$side" "$mode") >"$dir.out" 2>"$dir.log" || {
            tail -15 "$dir.log" >&2; exit 1;
        }
        if [ "$side" = rust ]; then
            cmp "$work/reference.$mode.out" "$dir.out"
            # Asynchronous script workers can log in a different order.
            case "$mode" in
                pad|motion|extra) cmp "$work/reference.$mode.log" "$dir.log" ;;
            esac
        fi
    done
done
echo 'HID matched 197 SDK registrations and synthetic controller, motion, touch, vibration and script trials'
