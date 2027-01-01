#!/bin/sh
# Compare pinned command allocation, control traversal and expansion at the
# same guest addresses. Only this synthetic oracle compiles the engine code.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_record.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}

sed -n '
    /^static void \*grow_pool_table(/,/^}/p
    /^#define CB(c)/p
    /^static uint8_t \*align8(/,/^NVN(nvnCommandBufferAddCommandMemory,/ { /^NVN(/!p; }
    /^static void ctl_set(/,/^NVN(nvnCommandBufferAddControlMemory,/ { /^NVN(/!p; }
    /^static __attribute__.* \*cmd_alloc_slow(/,/^\/\/ A recording starts/p
    /^typedef struct .* ctl_iter;$/,/^static int ctl_handle_ok(/ { /^static int ctl_handle_ok(/!p; }
    /^static __attribute__.* nvn_piece_record_bad(/,/^\/\/ In real NVN/p
    /^static size_t rec_expand(.*);$/,/^}/p
    /^\/\/ A compact record.s canonical records/,/^static void copy_view(/ { /^static void copy_view(/!p; }
' "$pkg/hle_nvn.c" | sed 's/nvn_rec_linear/ref_linear/g' > "$work/reference.inc"
sed -n '
    /^void feo_nvn_sync_written(/,/^uint8_t \*feo_nvn_sync_copy_alloc(/p
    /^uint8_t \*feo_nvn_commands_alloc(/,/^}/p
' installer/src/nvn_objects.rs | sed 's/feo_nvn_/ref_/g' >> "$work/reference.inc"
sed -n '/^_Static_assert(sizeof(hostseg_t)/,/^} feo_nvn_record_pool =/p' \
    installer/src/nvn_runtime.rs >> "$work/reference.inc"
cat > "$work/oracle.c" <<'C'
#include <assert.h>
#include <stdarg.h>
#include <stdatomic.h>
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_obj.h"
#include "reference.inc"

uint64_t trial_frame;
uint64_t dm_nvn_frame_count(void) { return trial_frame; }
char messages[8192];
void dm_log(const char *fmt, ...) {
    size_t pos = strlen(messages);
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(messages + pos, sizeof messages - pos, fmt, ap);
    va_end(ap);
    assert(n > 0 && (size_t)n < sizeof messages - pos);
}
void feo_nvn_ctl_chunk_close(cmd_t *c) { ctl_chunk_close(c); }
void feo_nvn_ctl_push(cmd_t *c, uint64_t e) { ctl_push(c, e); }
void feo_nvn_ctl_flush(cmd_t *c) { ctl_flush(c); }
size_t ref_expand(op_hdr h, const uint8_t *p, uint8_t *out) { return rec_expand_h(h, p, out); }
size_t ref_size(const cmd_t *c, int empty, size_t n) { return hostseg_size(c, empty, n); }
uint8_t *ref_alloc(cmd_t *c, uint32_t n) { return cmd_alloc(c, n); }
void ref_dump(void) { cs_dump(); }
extern void check_record(void);
int main(void) { check_record(); }
C
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cat native/nvn_record.rs native/checks/nvn_record.rs > "$work/port.rs"
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib "$work/port.rs" -o "$work/port.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$pkg" -I"$pkg/include" -Iengine/dm/host "$work/oracle.c" "$work/port.a" -o "$work/check"
unset DM_NVN_CMDSTAT DM_NVN_CBLOG
"$work/check"
DM_NVN_CMDSTAT=1 DM_NVN_CBLOG=1 "$work/check"
