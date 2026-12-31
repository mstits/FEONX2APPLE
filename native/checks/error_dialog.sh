#!/bin/sh
# Exercise only the mock front ends in t_err and error_dialog.rs.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
feature=
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Use a matching LLVM clang via CC. As in registration.h, exclude
        # only the contiguous section data from sanitizer redzones.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]'
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for unit in hle_bigstack hle_err; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$host/$unit.c" -o "$work/$unit.o"
done
for path in "$work/dm-work" "$work/root" "$work/game"; do
    mkdir -p "$path"
    printf '%s\000\000\000\000' "${path##*/}" | dd of="$path/control.nacp" bs=1 seek=$((0x30a8)) 2>/dev/null
done

run() {
    label=$1
    shift
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/error_dialog.rs -Clink-arg="$work/hle_bigstack.o" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$label"
    for mode in home root romfs; do
        case "$mode" in
            home) category=dm-work; set -- ;;
            root) category=root; set -- DM_ROOT="$work/root/" ;;
            romfs) category=game; set -- DM_ROOT="$work/root" DM_ROMFS="$work/game/romfs///" ;;
        esac
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$@" "$work/$label" \
            > "$work/$label.$mode.out" 2>"$work/$label.$mode.log" || {
                tail -6 "$work/$label.$mode.log"; exit 1;
            }
        grep -qF "Error code 2-$category-0001" "$work/$label.$mode.out"
    done
}
run reference "$@" -Clink-arg="$work/hle_err.o"
src=native/error_dialog.rs
if [ -n "$san" ]; then
    sed 's/^#\[unsafe(link_section = "__DATA,swforce")\]/#[sanitize(address = "off")]\n&/' \
        "$src" > "$work/error_dialog.rs"
    src="$work/error_dialog.rs"
fi
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/error.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$PWD/native/control_path.rs"] mod control_path;
#[path="$src"] mod error_dialog;
RS
run native "$@" -Clink-arg=-Wl,-u,_feo_error_services -Clink-arg="$work/error.a"
for mode in home root romfs; do
    for suffix in out log; do
        cmp "$work/reference.$mode.$suffix" "$work/native.$mode.$suffix"
    done
done
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fsanitize=address,undefined -fno-sanitize-recover=all -fno-sanitize-link-runtime \
        "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi
"$cc" -Wall -Werror -Wno-unused-function -O1 -mcpu="$cpu" -I"$host" \
    "$host/tests/t_err.c" "$work/hle_bigstack.o" "$work/error.a" \
    -Wl,-dead_strip -Wl,-u,_feo_error_services "$@" -o "$work/t_err"
env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/t_err" > "$work/log" 2>&1 || { tail -40 "$work/log"; exit 1; }
tail -1 "$work/log"
echo 'Error dialogs matched 256 ordinary and 256 guarded trials across three control paths'
