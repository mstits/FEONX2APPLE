#!/bin/sh
# Compare the NVN sampler API without a guest or Metal device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_sampler.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn
sed -n '
    /^#define SB(b)/,/^\/\/ ---------- Programs ----------/p
    /^NVN(nvnSamplerBuilderSetReductionFilter,/,/^\/\/ Texture builder \/ texture \/ view/p
' "$pkg/hle_nvn.c" > "$work/reference.inc"
test "$(grep -c '^NVN(nvnSampler' "$work/reference.inc")" = 34

set --
# Address mode uses a Clang matching nightly Rust's LLVM version.
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/checks/nvn_sampler.rs -o "$work/sampler.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_sampler.c "$work/sampler.a" -o "$work/check"
"$work/check"
