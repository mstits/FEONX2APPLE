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

# Keep the overloads, names, reasons and argument types from the pin. Group
# each parameter into one token tree for the Rust sdk! macro.
export FEO_HID_ENTRIES="$work/entries.rs"
{
    echo 'sdk! {'
    sed '/^#include /d' "$host/hle_hid.c" |
        "$cc" -x c -E -P '-DHLE_FORCE(name,why,ret,cb,...)=FEO(cb,name,why,ret,(__VA_ARGS__))' - |
        perl -ne 'while (/FEO\((\w+),((?:"[^"]*" *)+),((?:"[^"]*" *)+),(\w+),\(([^)]*)\)\)/g) {
            my ($id, $name, $reason, $ret, $args) = ($1, $2, $3, $4, $5);
            my $params = join ",", map {"[$_]"} split /, */, ($args eq "void" ? "" : $args);
            print "$id $name, $reason, $ret ($params)\n";
        }'
    echo '}'
} > "$FEO_HID_ENTRIES"
test "$(grep -c '^h_' "$FEO_HID_ENTRIES")" -eq 197
set --
san=
feature=
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        set -- +nightly -Zsanitizer=address --cfg feo_asan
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
"$cc" $san -Wall -Werror -Wno-unused-function -mcpu="$cpu" -O2 -I"$host" \
    -c "$host/hle_hid.c" -o "$work/hle_hid.o"
helpers() {
    "$cc" "$@" -Wall -Werror -Wno-unused-function -mcpu="$cpu" -O2 -I"$host" \
        -c "$host/hle_bigstack.c" -o "$work/hle_bigstack.o"
    # Expose the two inline functions from the pinned oracle under separate
    # names, so they cannot resolve to the implementation under test.
    sed -E -e '/^#pragma once/d' -e 's/^static inline void (motion_(reset|update))\(/void reference_\1(/' \
        "$host/motion_fusion.h" |
        "$cc" "$@" -mcpu="$cpu" -Wall -Werror -Wno-unused-function -O2 -x c -c - -o "$work/motion_fusion.o"
}
build() {
    side=$1
    shift
    rustc "$@" --edition 2024 -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -O \
        native/checks/hid.rs -Clink-arg="$work/hle_bigstack.o" -Clink-arg="$work/motion_fusion.o" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$side"
}
helpers $san
if [ -n "$san" ]; then
    # Apple Clang and nightly Rust supply incompatible sanitizer runtimes.
    # Instrument the pinned code in one process and the Rust driver and
    # fixture in the other. Link each process only to its own runtime.
    rt=$("$cc" --print-resource-dir)/lib/darwin
    build reference +nightly --cfg feo_asan -Clink-arg="$work/hle_hid.o" \
        -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
    helpers
else
    build reference -Clink-arg="$work/hle_hid.o"
fi
build rust "$@" -Clink-arg="$work/rust.a" -Clink-arg=-Wl,-u,_feo_hid_services \
    -Clink-arg=-Wl,-u,_feo_hid_motion_services -Clink-arg=-Wl,-u,_feo_hid_extra_services
for side in reference rust; do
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
