#!/bin/sh
# Compare the pinned sync and command list handlers with their Rust ABI peers.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_sync.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
# The callback logger counts calls globally in the shared allocator. Use the
# separately checked command statistics for per-run allocation accounting.
unset DM_NVN_CBLOG

# Both run against the same segment allocator and record interpreter. Route
# its control operations to the corresponding implementation in each run.
sed -n '
    /^static void \*grow_pool_table(/,/^}/p
    /^NVN(nvnSyncInitialize,/,/^static _Atomic uint64_t g_sync_ns;/p
    /^static int nvn_sync_gpu_point(/,/^NVN(nvnEventBuilderSetDefaults,/ {
        /^NVN(nvnEventBuilderSetDefaults,/!p
    }
    /^#define CB(c)/,/^static size_t rec_expand(/ {
        /^static size_t rec_expand(/!p
    }
    /^NVN(nvnCommandBufferWaitEvent,/,/^\/\/ ---------- Render commands:/p
    /^NVN(nvnCommandBufferSetDebugLabel,/p
    /^NVN(nvnCommandBufferGetCommandMemoryUsed,/,/^NVN_NOPROTO(nvnCommandBufferSetControlMemoryCallbackEnabled,/p
' "$pkg/hle_nvn.c" | sed '
    /^static void ctl_push(.*) {/s/{/{ if (compare) { feo_nvn_ctl_push(o, e); return; }/
    /^static void ctl_flush(.*) {/s/{/{ if (compare) { feo_nvn_ctl_flush(o); return; }/
    /^static void ctl_chunk_close(.*) {/s/{/{ if (compare) { feo_nvn_ctl_chunk_close(o); return; }/
' > "$work/reference.inc"
sed -n '/^NVN/ s/) {.*/)/p' "$work/reference.inc" > "$work/abi.inc"
test "$(wc -l < "$work/abi.inc")" -eq 39

# Pull the actual installer accessors into the fixture as well.
awk '
    /^[a-z_0-9A-Z *]+feo_nvn_(sync_[a-z_]+|commands_alloc|vpool_taken)\(/ { copy = !/}$/; print; next }
    copy { print; if (/^}/) copy = 0 }
' installer/src/nvn_objects.rs > "$work/accessors.inc"

rustc --edition 2024 -Dwarnings -O -Ctarget-cpu="$cpu" --test native/nvn_sync.rs -o "$work/sizes"
"$work/sizes"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/nvn_sync.rs -o "$work/sync.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_sync.c "$work/sync.a" -o "$work/check"
"$work/check"
