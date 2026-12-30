#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
nvn="$work/dm/gfx/nvn"
mkdir -p "$nvn"
for name in nvn_pso_ds nvn_depth_clear nvn_border nvn_gpu_keep nvn_gmem_map dmsh_abi; do
    cp "engine/dm/gfx/nvn/$name.h" "$nvn/"
done
"${FEO_INSTALL:-target/release/feo-install}" adapt metal_state "$work"

# For full instrumentation set CC to clang matching nightly Rust (e.g. LLVM 22).
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
set --
for name in coalesce plan fill radix_build; do
    set -- "$@" "-Dnvn_gmem_$name=ref_nvn_gmem_$name"
done
"$cc" -mcpu="$cpu" -O2 -Wall -Werror $san -x c -Dstatic= -Dinline= "$@" \
    -include engine/dm/gfx/nvn/nvn_gmem_map.h -c /dev/null -o "$work/reference.o"
set --
if [ -n "$san" ]; then set -- +nightly -Zsanitizer=address -Coverflow-checks=yes; fi
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib native/gmem.rs -o "$work/gmem.a"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/gmem.rs -Clink-arg="$work/reference.o" -Clink-arg="$work/gmem.a" -o "$work/check"
"$work/check"

# Upstream CPU emulation of shader reads through the staged header and Rust ABI.
"$cc" -mcpu="$cpu" -O1 -Wall -Werror -fsanitize=address,undefined -fno-sanitize-recover=all \
    -I"$nvn" engine/dm/host/tests/t_gmem_map.c "$work/gmem.a" -o "$work/upstream"
"$work/upstream"
