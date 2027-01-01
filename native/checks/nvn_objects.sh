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
cp "$pkg"/dmsh_abi.h "$pkg"/hle_nvn.c "$pkg"/hle_nvn_teardown.inc "$tree/"
cp "$pkg/include/nvn.h" "$tree/include/"
for i in fstep obj protos queue tex mtl rec raytrace accel timestamp; do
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
# Every NVN registration in the pin now imports a Rust handler.
sed -En 's/^NVN(_NOPROTO)?\((nvn[[:alnum:]_]+),.*/_e_\2/p' "$pkg/hle_nvn.c" | sort > "$work/expected"
nm -j "$work/host.o" | grep '^_e_nvn' | sort > "$work/actual"
test "$(wc -l < "$work/expected")" -eq 591
cmp "$work/expected" "$work/actual"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
rustc --cfg feo_host_msl --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 \
    -Dwarnings -O --crate-type lib --emit=obj native/checks/nvn_objects.rs -o "$work/bindings.o"
filter='^_(h_nvn.*|feo_nvn_reset_.*|feo_nvn_ctl_.*|feo_nvn_write_texels)$'
nm -u "$work/host.o" | grep -E "$filter" | sort > "$work/imports"
nm -gUj "$work/bindings.o" | grep -E "$filter" | sort > "$work/exports"
test "$(wc -l < "$work/imports")" -eq 598
cmp "$work/imports" "$work/exports"
# Check helpers shared with Metal replay and the scaler even when hle_nvn.c
# itself has no direct reference. Also verify all C callbacks that the Rust
# implementations still call and the installer roster for the handlers.
nm -gUj "$work/host.o" | sort > "$work/host_exports"
nm -gUj "$work/bindings.o" | sort > "$work/rust_exports"
for helper in nvn_dpool_base prog_key prog_code_len feo_nvn_tex_snap; do
    grep -qx "_$helper" "$work/rust_exports"
done
nm -u "$work/bindings.o" | grep '^_feo_nvn_' | sort > "$work/callbacks"
comm -23 "$work/callbacks" "$work/host_exports" > "$work/missing"
test ! -s "$work/missing"
sed -En 's/^    "(h_nvn[[:alnum:]_]+)",.*/_\1/p' installer/src/ported.rs | sort > "$work/kernels"
grep '^_h_nvn' "$work/exports" > "$work/handlers"
test "$(wc -l < "$work/handlers")" -eq 591
cmp "$work/handlers" "$work/kernels"
sed 's/^_e_/_h_/' "$work/expected" > "$work/pinned_handlers"
cmp "$work/handlers" "$work/pinned_handlers"
comm -12 "$work/host_exports" "$work/rust_exports" > "$work/duplicates"
test ! -s "$work/duplicates"
echo 'NVN object ABI matched 591 registered Rust functions plus pool, program, command and texture helpers, with identical ARM32 bridges'
