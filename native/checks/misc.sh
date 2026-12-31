#!/bin/sh
# Differential checks over the pinned service table with synthetic guest data.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-misc.XXXXXXXX")
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
src=$PWD/native/misc.rs
set --
feature=
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Use Clang matching Rust nightly. Keep only the contiguous Mach-O
        # table free of redzones, as in the engine's registration.h.
        san=-fsanitize=address
        feature='#![feature(sanitize)]'
        set -- +nightly -Zsanitizer=address
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" > "$work/misc.rs"
        src=$work/misc.rs
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Preserve all original handlers but put the reference registrations in a
# separate section of the same executable, so calls can use identical buffers.
for file in hle.h hle_misc.c; do
    sed -e 's/"swforce"/"swref"/g' \
        -e 's/dm_native_window_offscreen/reference_window_offscreen/g' \
        "$host/$file" > "$work/$file"
done
for input in "$work/hle_misc.c" "$host/hle_bigstack.c"; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$input" -o "$work/$(basename "$input").o"
done
rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/misc.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod misc;
RS
rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    native/checks/misc.rs -Clink-arg="$work/hle_bigstack.c.o" \
    -Clink-arg="$work/hle_misc.c.o" -Clink-arg="$work/misc.a" \
    -Clink-arg=-Wl,-dead_strip,-u,_feo_misc_services -o "$work/check"
unset DM_AOC_DIR DM_AOC_OWNED
mkdir "$work/addons"
DM_AOC_DIR="$work/addons" "$work/check" "$work/addons" 2>"$work/output" || { tail -12 "$work/output"; exit 1; }
# Paired calls should produce identical diagnostics, including first-use logs.
awk 'NR%2 {line=$0; next} $0!=line {print line; print; bad=1; exit}
    END {exit (bad || NR%2 || NR<30000)}' "$work/output"
for n in 0 1 2; do
    case $n in
        0) unset DM_AOC_DIR ;;
        1) export DM_AOC_DIR="$work/addons" DM_AOC_OWNED=0 ;;
        2) export DM_AOC_DIR="$work/missing" DM_AOC_OWNED=1 ;;
    esac
    "$work/check" 2>"$work/output" || { tail -12 "$work/output"; exit 1; }
    awk 'NR%2 {line=$0; next} $0!=line {bad=1} END {exit (bad || NR!=4)}' "$work/output"
done
