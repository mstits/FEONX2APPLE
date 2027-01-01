#!/bin/sh
# Exercise acquire and finalization with synthetic present receipts only.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_acquire.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn
sed -n '
    /^typedef struct acq_wait acq_wait_t;/p
    /^static int window_active(/p
    /^static int window_image(/,/^}/p
    /^struct acq_wait {/,/^};/p
    /^static pthread_mutex_t acq_mu = /p
    /^static pthread_cond_t acq_cv = /p
    /^static uint64_t nvn_acq_unref_take_ticket(.* {$/,/^}/p
    /^static void acq_wait_unref(acq_wait_t .* {$/,/^}/p
' "$pkg/hle_nvn.c" > "$work/helpers.inc"
sed -n '
    /^NVN(nvnWindowAcquireTexture,/,/^}/p
    /^NVN(nvnWindowFinalize,/,/^}/p
    /^NVN(nvnQueueAcquireTexture,/,/^}/p
' "$pkg/hle_nvn.c" | sed 's/h_nvnWindowAcquireTexture/ref_nvnWindowAcquireTexture/g' > "$work/reference.inc"
test "$(grep -c '^NVN(' "$work/reference.inc")" = 3

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/nvn_acquire.rs -o "$work/acquire.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_acquire.c "$work/acquire.a" -o "$work/check"
"$work/check"
