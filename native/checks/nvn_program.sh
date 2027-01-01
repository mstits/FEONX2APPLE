#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_program.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn
# Only the original lifetime and metadata routines participate. Both sides
# receive identical simulated catalog, stage-ID and backend callbacks.
sed -n '
    /^#define OLOG(/p
    /^#define ONCE_LOG(/p
    /^static pthread_mutex_t g_pk_mu/,/^#define NVN2_KEY_CTL/p
    /^int prog_key(/,/^\/\/ ---------- Sync/p
    /^NVN(nvnProgramSetDebugLabel,/p
    /^typedef struct .* shader_data_ext;$/,/^}/p
    /^\/\/ NVN2 program builders retain/,/^_Static_assert(sizeof(prog_builder_t)/p
    /^NVN(nvnProgramInitializeFromBuilder,/,/^NVN_NOPROTO(nvnProgramGetScratchBytesPerWarp,/p
    /^NVN_NOPROTO(nvnProgramSetSampleShading,/p
' "$pkg/hle_nvn.c" | sed 's/h_nvnProgram/ref_nvnProgram/g' > "$work/reference.inc"
test "$(grep -Ec '^NVN(_NOPROTO)?\(' "$work/reference.inc")" = 9
sed -n '/^static void pk_free_cb(/,/^}/p' "$pkg/hle_nvn_teardown.inc" >> "$work/reference.inc"
sed -n '/pthread_mutex_lock(&g_pk_mu);/,/pthread_mutex_unlock(&g_pk_mu);/p' "$pkg/hle_nvn_teardown.inc" > "$work/cleanup.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/nvn_program.rs -o "$work/program.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -framework CoreFoundation \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_program.c "$work/program.a" -o "$work/check"
unset DM_NVN_SHDUMP DM_NVN_PROGTRACE
"$work/check"
DM_NVN_SHDUMP=1 DM_NVN_PROGTRACE=0102030405060708 "$work/check"
