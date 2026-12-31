#!/bin/sh
# Compare the pinned operating environment with the Rust callbacks on synthetic
# profiles. Use ordinary and guarded stacks, with no guest or front end.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
feature=
src="$PWD/native/oe.rs"
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![cfg_attr(candidate,feature(sanitize))]'
        # Keep swforce a contiguous array with no sanitizer padding.
        sed 's/^#\[unsafe(link_section = "__DATA,swforce")\]/#[sanitize(address = "off")]\n&/' \
            "$src" >"$work/oe.rs"
        src="$work/oe.rs"
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for unit in hle_bigstack hle_oe; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -DDM_GAME_PROFILE_IMPL -c "$host/$unit.c" -o "$work/$unit.o"
done

run() {
    label=$1
    shift
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        -Clink-arg="$work/hle_bigstack.o" -Clink-arg=-Wl,-dead_strip - -o "$work/$label" <<RS
$feature
#![allow(dead_code)]
#[path="$PWD/native/profile.rs"] mod profile;
#[path="$PWD/native/game_profile.rs"] mod game_profile;
#[cfg(candidate)] #[path="$PWD/native/control_path.rs"] mod control_path;
#[cfg(candidate)] #[path="$PWD/native/force.rs"] mod force;
#[cfg(candidate)] #[path="$PWD/native/service.rs"] mod service;
#[cfg(candidate)] #[path="$src"] mod oe;
#[path="$PWD/native/checks/oe.rs"] mod checks;
fn main() { checks::run(); }
RS
    for mode in profile file script; do
        case "$mode" in
            script) set -- DM_OE_SCRIPT='focus=3@0,opmode=0@0,bg=1@0,bg=0@0,opmode=1@0' ;;
            profile) set -- DM_ROMFS="$work/romfs///" DM_GFX_SCALE=2 ;;
            file) set -- DM_CONTROL_NACP="$work/control.nacp" DM_LANG=es-419 \
                 DM_GFX_SCALE=3 DM_PREV_PROGRAM=16 DM_LAUNCH_PARAM="$work/params" ;;
        esac
        printf 'synthetic launch' >"$work/params"
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$@" "$work/$label" \
            >"$work/$label.$mode.out" 2>"$work/$label.$mode.log" || {
                tail -12 "$work/$label.$mode.log"; exit 1;
            }
    done
}
run reference "$@" -Clink-arg="$work/hle_oe.o"
run native "$@" --cfg candidate -Clink-arg=-Wl,-u,_feo_oe_services
for mode in profile file script; do
    cmp "$work/reference.$mode.out" "$work/native.$mode.out"
done
echo 'Operating environment matched all 67 handlers, 256 ordinary and 256 guarded trials per source, scripted transitions, notification waits and ARM32 wakeups'
