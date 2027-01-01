#!/bin/sh
# Differential tests for sampled tables using the image-pool fixture's
# synthetic CPU buffers. The pinned code supplies the registration ABI.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m5_pool.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver; do
    "$install" adapt "$part" "$work"
done
awk '
/^enum \{ REG_LOG =/ { emit=1 }
/^static int reg_read\(/ { ending=1 }
/^typedef struct \{ int ok, view_pkg;/ { emit=1; ending=2 }
/^enum \{ POOL_SEEN_WORDS =/ || /^enum \{ POOL_SEEN_TYPES =/ || /^static inline unsigned seen_sec/ || /^static inline int pool_seen\(/ || /^static int (tex_reg_target_of|tex_reg_target|fmt_compressed|pool_lk|pool_bridge_pair)\(.*\) \{/ { print }
/^static inline int pool_seen_t\(/ || /^static inline int pool_table_len\(.*\) \{/ { emit=1; ending=1 }
emit { print }
ending==1 && /^}/ || ending==2 && /} treg_t;/ { emit=0; ending=0 }
' "$nvn/nvn_mtl.m" | sed '/^static inline int pool_seen(int /i\
static uint32_t g_seen_done[POOL_SEEN_WORDS], g_seen_typed[10][POOL_SEEN_WORDS];
' > "$work/shared.h"

sed -n '
1,/^static void plog_build_k(/p
/^static void plog_build_k(/,/^}/{ /^static void plog_build_k(/!p; }
/^static void store(/,/^}/p
' native/checks/metal_late_image.m | sed 's/, g_psnap_gen;/;/;s/POOL_SNAPS = 24, //;s/^static int nvn_sparse_pool/int nvn_sparse_pool/' > "$work/doubles.inc"
for side in pin port; do
    src="$nvn/nvn_mtl.m"
    set --
    if [ "$side" = port ]; then src="$stage/nvn_mtl.m"; set -- --cfg pool_port; fi
    sed -n '
        /^#define POOL_SNAPS /p
        /^enum { POOL_IDS_MAX = /,/^static pool_snap g_psnap/p
        /^static uint64_t g_psnap_gen = /,/^\/\/ Whether a registered texture.s storage/p
        /^typedef struct { uint32_t bits\[POOL_SEEN_WORDS\]/p
        /^typedef struct { int samp, dtt, dpf, base; } feo_m5_pool_key/p
        /^static feo_m5_stands g_stands /p
    ' "$src" > "$work/state.inc"
    cat >> "$work/state.inc" <<'C'
#define plog_build(q,n,b) plog_build_k((int)((q)-g_psnap),n,b)
#define plog_add_lead(q,i,r,l) plog_add_lead_k((int)((q)-g_psnap),i,r,l)
C
    awk '
        /^static uint64_t pool_entry\(int samp,/ || /^typedef struct \{ void \*object, \*data; uint64_t position; } feo_m5_allocation/ { emit=1 }
        /^\/\/ Fold shader reads from g_seen_buf/ { emit=0 }
        /^static uint64_t pool_walk\(int samp,/ || /^extern int feo_m5_pool_gpu/ { emit=1 }
        /^static inline int pool_table_len\(.*\) \{/ { omit=1 }
        /^    if \(!samp && g_(stat_pool_builds|walk_stats.builds) % 500/ { if ($0 ~ /walk_stats/) print "return 0; }"; else print "*out=b;return p->gpu; }"; exit }
        emit && !omit { print }
        omit && /^}/ { omit=0 }
    ' "$src" > "$work/walk.inc"
    "$cc" -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable -Wno-unused-but-set-variable -fobjc-arc \
        -I"$work" -I"$nvn" -I"$nvn/include" -c native/checks/metal_m5_pool.m -o "$work/$side.o"
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O -Clink-arg="$work/$side.o" \
        -lframework=Foundation native/checks/metal_m5_pool.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/pin.out" "$work/port.out"
echo 'Sampled Metal table data, leads, retirements, patch logs and lifetimes matched 320 histories'
