#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
repo=$PWD
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cargo build --release --locked -p feo-install --bin feo-compile
(
    cd engine/dm/host
    "$repo/target/release/feo-compile" metal --sdk macosx --min 26.6 \
        "$work/host_msl_gen.h" ../gfx/msl/*.metal
    clang -O2 -fobjc-arc -I"$work" -Dhost_msl_lib=reference_lib \
        -Dhost_msl_bytes=reference_bytes -c ../gfx/nvn/host_msl.m -o "$work/reference.o"
)
FEO_MSL_TABLE="$work/host_msl_gen.rs" rustc --edition=2024 -Dwarnings -O \
    -Ctarget-cpu=native --test native/metal_library.rs -Clink-arg="$work/reference.o" \
    -o "$work/probe"
"$work/probe" --nocapture
