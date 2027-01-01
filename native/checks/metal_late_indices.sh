#!/bin/sh
# Compare actual pre- and post-adaptation driver loops with a CPU-only arena.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo_indices.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do "$install" adapt "$part" "$work"; done
unset DM_NVN_IXCLOG

# Use each driver's own replay cursor. Replace only the lazy shader loads
# with nil encoders. All mappings, jobs and launch sizes reach the fixture.
extract() {
    awk '
        /^#define GAME_BARRIER_FULL |^static uint64_t sp_pages_n\(.*\{ / {print}
        /^static const uint8_t \*g_exec_next;/ {emit=1}
        /^static void draw\(const p_draw \*dw, const p_draw_idx \*di\);/ {emit=0}
        /^#define IXC_MAX / {emit=1}
        /^\/\/ The face-split pass/ {emit=0}
        /^static void wide_run\(.*\) \{/ {emit=1}
        /^(extern|static inline) int ix_has_index\(/ {emit=0}
        /^static const trst_ent \*trst_run\(.*\) \{/ {emit=1}
        /^\/\/ Diagnostic DM_NVN_UBP_CHECK/ {emit=0}
        /^static int big_ind_resolve\(.*\) \{/ {emit=1}
        /^\/\/ ---------- Indirect-count/ {emit=0}
        /} feo_sparse_memo;|^static int ib_is_sparse\(.*\) \{/ {emit=1}
        /} sib_slot;/ {exit}
        emit && /^    static id<MTLComputePipelineState> ps.*static int failed;/ {
            if (/ps\[2\]/) print "    id<MTLComputePipelineState> ps[2] = {nil,nil};"
            else print "    id<MTLComputePipelineState> ps = nil;"
            print "    id<MTL4ArgumentTable> at = nil;"
            load_shader=1
        }
        load_shader && /if \(!at\) \{ failed = 1;/ {load_shader=0; next}
        emit && !load_shader {print}
    ' "$1/nvn_mtl.m" > "$work/indices.inc"
}
run() {
    name=$1
    dir=$2
    shift 2
    extract "$dir"
    if [ "$name" = port ]; then grep -q 'feo_ix_restart_jobs(g_trst' "$work/indices.inc"; fi
    "${CC:-clang}" $sanitize -mcpu="$cpu" -O2 -fobjc-arc -fblocks -Wall -Wextra -Werror \
        -Wno-unused-function -Wno-unused-variable -I"$work" -I"$nvn" -I"$nvn/include" \
        -c native/checks/metal_late_indices.m -o "$work/fixture.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        --cfg "$name" -Clink-arg="$work/fixture.o" -l framework=Foundation \
        native/checks/metal_late_indices.rs -o "$work/$name"
    "$work/$name" > "$work/$name.bin"
}
compare() {
    run reference "$nvn" "$@"
    run port "$stage" "$@"
    cmp "$work/reference.bin" "$work/port.bin"
}
sanitize=
case ${FEO_SANITIZER:-} in
    "") compare ;;
    address)
        # Apple Clang and Rust use distinct sanitizer runtimes.
        sanitize="-fsanitize=address,undefined -fno-sanitize-recover=all"
        compare -Clinker="${CC:-clang}" -Cdefault-linker-libraries=yes -Clink-arg=-fsanitize=address,undefined
        sanitize=
        compare +nightly -Zsanitizer=address -Coverflow-checks=yes
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
echo "Metal index conversion, widening, restart, indirect resolution and sparse mapping matched in 320 synthetic rounds"
