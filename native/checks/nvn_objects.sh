#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
export LC_ALL=C
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_objects.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
compiler=${FEO_COMPILE:-"$PWD/target/release/feo-compile"}
pkg=engine/dm/gfx/nvn
tree="$work/dm/gfx/nvn"
mkdir -p "$tree/include" "$work/dm/host" "$work/headers"
cp engine/dm/host/dm.h engine/dm/host/game_profile.h "$work/dm/host/"
cp "$pkg"/hle_nvn.c "$pkg"/hle_nvn_teardown.inc "$tree/"
cp "$pkg/include/nvn.h" "$tree/include/"
for i in obj protos queue tex mtl rec raytrace accel timestamp; do
    cp "$pkg/nvn_$i.h" "$tree/"
done
(cd "$work/dm/host" && "$compiler" arm32 "$work/before.h")
"$install" adapt nvn_state "$work"
"$install" adapt nvn_objects "$work"
if "$install" adapt nvn_objects "$work" 2>/dev/null; then
    echo 'Unexpected NVN object revision accepted' >&2
    exit 1
fi
(cd "$work/dm/host" && "$compiler" arm32 "$work/after.h")
cmp "$work/before.h" "$work/after.h"
cmp "$work/before.rs" "$work/after.rs"

# Compile against one copy of each header. Only teardown and hle_nvn.c
# change in this adapter. Check the exact symbol set on both sides.
cp "$tree/hle_nvn_teardown.inc" "$work/headers/"
"${CC:-clang}" -mcpu="$cpu" -O1 -Wall -Werror -I"$work/headers" -I"$pkg" \
    -I"$pkg/include" -Iengine/dm/host -x c -c -o "$work/host.o" - < "$tree/hle_nvn.c"
# Check the complete registration roster, including the remaining C handlers.
sed -En 's/^NVN(_NOPROTO)?\((nvn[[:alnum:]_]+),.*/_e_\2/p' "$pkg/hle_nvn.c" | sort > "$work/expected"
nm -j "$work/host.o" | grep '^_e_nvn' | sort > "$work/actual"
test "$(wc -l < "$work/expected")" -eq 591
cmp "$work/expected" "$work/actual"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 \
    -Dwarnings -O --crate-type lib --emit=obj native/checks/nvn_objects.rs -o "$work/bindings.o"
filter='^_(h_nvn.*|feo_nvn_reset_pools)$'
nm -u "$work/host.o" | grep -E "$filter" | sort > "$work/imports"
nm -gUj "$work/bindings.o" | grep -E "$filter" | sort > "$work/exports"
test "$(wc -l < "$work/imports")" -eq 399
# Metal replay and capture consume nvn_dpool_base directly in nvn_mtl.m.
nm -gUj "$work/bindings.o" | grep -qx _nvn_dpool_base
if nm -gUj "$work/host.o" | grep -qx _nvn_dpool_base; then
    echo 'Duplicate NVN pool base implementation' >&2
    exit 1
fi
cmp "$work/imports" "$work/exports"
nm -gUj "$work/host.o" | sort > "$work/host_exports"
comm -12 "$work/host_exports" "$work/exports" > "$work/duplicates"
test ! -s "$work/duplicates"
echo 'NVN object ABI matched 398 registered Rust functions and two pool helpers, with identical ARM32 bridges'
