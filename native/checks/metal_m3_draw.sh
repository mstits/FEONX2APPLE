#!/bin/sh
# Exercise independently testable replay logic, including fence-delayed
# scratch reuse and descriptor relocation. No Metal device is required.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m3-draw.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for module in align arena convert descriptor draw fetch functions handles queue views; do
    rustc "$@" --edition=2024 --test -Dwarnings -O -Ctarget-cpu="${FEO_CPU:-native}" \
        "native/metal_m3_$module.rs" -o "$work/$module"
    "$work/$module"
done
