#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_state.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
pkg=engine/dm/gfx/nvn
tree="$work/dm/gfx/nvn"
mkdir -p "$tree/include" "$work/dm/host"
cp "$pkg"/hle_nvn.c "$pkg"/nvn_obj.h "$pkg"/nvn_protos.h "$tree/"
cp "$pkg/include/nvn.h" "$tree/include/"

# Both generated tables must preserve every NVN signature.
compiler=${FEO_COMPILE:-"$PWD/target/release/feo-compile"}
(cd "$work/dm/host" && "$compiler" arm32 "$work/before.h")
"$install" adapt nvn_state "$work"
if "$install" adapt nvn_state "$work" 2>/dev/null; then
    echo 'Unexpected NVN implementation revision accepted' >&2
    exit 1
fi
(cd "$work/dm/host" && "$compiler" arm32 "$work/after.h")
cmp "$work/before.h" "$work/after.h"
cmp "$work/before.rs" "$work/after.rs"

# Compile the complete installed translation unit against one copy of each
# engine header. Verify all 78 implementations have left the C object.
"${CC:-clang}" -mcpu="$cpu" -O1 -Werror -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    -x c -c -o "$work/host.o" - < "$tree/hle_nvn.c"
nm -u "$work/host.o" > "$work/imports"
test "$(grep -c '^_h_nvn.*State' "$work/imports")" = 78

# Pair the exact pinned implementations with their installer-generated
# declarations and registrations in a synthetic executable.
states() {
    sed -n '/^\/\/ ---------- State objects:/,/^static _Atomic uint64_t g_sub_wall_ns/ {
        /^static _Atomic uint64_t g_sub_wall_ns/!p
    }
    /^\/\/ Color state: alpha test function,/,/^\/\/ Builder and pool queries/p' "$1"
}
sed -n '/^#define B(x)/p' "$pkg/hle_nvn.c" > "$work/reference.inc"
states "$pkg/hle_nvn.c" >> "$work/reference.inc"
sed -n '/^typedef struct .* nvn_impl;$/,/^\/\/ Newer interfaces without prototypes/p' \
    "$pkg/hle_nvn.c" > "$work/installed.inc"
states "$tree/hle_nvn.c" >> "$work/installed.inc"
sed -n 's/^NVN(\([^,]*\),.*/ENTRY(\1)/p' "$work/reference.inc" > "$work/names.inc"

set --
# For address mode, set CC to Clang matching nightly Rust (LLVM 22).
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/nvn_state.rs -o "$work/state.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_state.c "$work/state.a" -o "$work/check"
"$work/check"
