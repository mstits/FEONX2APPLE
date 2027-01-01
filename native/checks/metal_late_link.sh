#!/bin/sh
# Simulated callback and clock steps exercise all waits without sleeping.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-late-link.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
src=engine/dm/gfx/nvn/nvn_mtl.m
stage="$work/dm/gfx/nvn/nvn_mtl.m"
mkdir -p "$(dirname "$stage")"
cp "$src" "$stage"
for part in formats metal_ops metal_driver_pr23; do
    "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
done
sed -n '/^int mtl_present_screen_ready(void) {/,/^void mtl_present_wait_texture(/{ /^void mtl_present_wait_texture(/!p; }
        /^static int present_wait_timeout(.*) {/,/^void mtl_present_wait(/p
        /^int mtl_link_wait_tick(int /,/^}/p
        /^static uint64_t g_link_started_tick;/,/^static id<CAMetalDrawable> g_prefetched_drawable;/{ /^static id<CAMetalDrawable> /!p; }' \
    "$src" >"$work/pinned.inc"
sed -n '/^static uint64_t g_link_started_tick;/,/^void feo_late_queue_wake(/p
        /^extern int feo_late_wait_ticket(/,/^}/p' "$stage" >"$work/installed.inc"
grep -q 'feo_late_wait_state =' "$work/installed.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 --crate-type staticlib -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Dwarnings -O native/metal_late_link.rs -o "$work/link.a"
run() {
    mode=$1; src=$2; shift 2
    sed -n '/^static struct timespec link_deadline(.*) {/,/^}/p' "$src" >"$work/deadline.inc"
    "${CC:-clang}" -mcpu="$cpu" -O2 -std=c11 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$work" $san native/checks/metal_late_link.c "$@" -Wl,-dead_strip -o "$work/$mode"
    "$work/$mode" >"$work/$mode.out"
}
run pinned "$src"
run installed "$stage" -DPORT "$work/link.a"
test -s "$work/pinned.out"
cmp "$work/pinned.out" "$work/installed.out"
echo 'Metal screen, ticket, drain, link and vsync waits matched 1,024 clock and callback histories each'
