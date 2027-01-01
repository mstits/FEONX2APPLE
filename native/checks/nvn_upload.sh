#!/bin/sh
# Replay the same synthetic page and Metal events through the pinned registry
# and Rust. Only the reference side uses C, including the pinned edge hash.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_upload.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn

cat > "$work/reference.c" <<'REFERENCE'
#include <pthread.h>
#include <stdatomic.h>
#include <stdarg.h>
#include <stdio.h>
#include <unistd.h>
#define nvn_ft_poll ref_poll
#define nvn_ft_written ref_written
#define nvn_ft_tracked ref_tracked
#define nvn_flushed ref_flushed
#include "nvn_obj.h"
#include "nvn_dirty.h"
#include "nvn_hmap.h"
#include "nvn_ft_hash.h"
_Static_assert(sizeof(tex_t) == 128 && offsetof(tex_t, serial) == 120 && offsetof(tex_t, L) == 48, "tex_t ABI");
_Static_assert(offsetof(pool_t, flags) == 4 && offsetof(pool_t, vp) == 24, "pool_t ABI");
int mtl_gpu_write_pending_range(uint64_t, uint64_t);
void capture_message(const char *);
void dm_log(const char *fmt, ...) {
    char text[768];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(text, sizeof text, fmt, ap);
    va_end(ap);
    capture_message(text);
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define die(...) abort()
void verify_upload(void);
int main(void) { verify_upload(); }
REFERENCE
sed -n '/^\/\/ Textures the CPU fills in place/,/^static uint64_t g_tex_reinit_warned;/p' \
    "$pkg/hle_nvn.c" | sed -E 's/^static void (fl_add|fl_drop|ft_flush|ft_drop_pool|ft_add|ft_del)\(/void ref_\1(/' >> "$work/reference.c"
sed -n '/^static void ft_cell_free_cb(/,/^}/p' "$pkg/hle_nvn_teardown.inc" >> "$work/reference.c"
echo 'void ref_reset(void) {' >> "$work/reference.c"
sed -n '/pthread_mutex_lock(&g_ft_poll_mu);/,/pthread_mutex_unlock(&g_fl_mu);/p' \
    "$pkg/hle_nvn_teardown.inc" >> "$work/reference.c"
echo '}' >> "$work/reference.c"
test "$(grep -c '^void ref_f' "$work/reference.c")" = 6

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/checks/nvn_upload.rs -o "$work/upload.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wl,-dead_strip \
    -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    "$work/reference.c" "$work/upload.a" -o "$work/check"
unset DM_NVN_FLUSH_UPLOAD DM_NVN_DIRTY_UPLOAD
"$work/check"
DM_NVN_FLUSH_UPLOAD=0 "$work/check"
DM_NVN_DIRTY_UPLOAD=0 "$work/check"
DM_NVN_FLUSH_UPLOAD=0 DM_NVN_DIRTY_UPLOAD=0 "$work/check"
DM_NVN_FLUSH_UPLOAD=00 DM_NVN_DIRTY_UPLOAD=false "$work/check"
