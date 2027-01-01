#!/bin/sh
# Exercise the pinned Foundation manifest reader and the staged Rust path.
# No Metal device, shader library or on-disk archive is opened.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_late_warm.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done
extract() {
    awk '
        /^static int small_working_set\(|^static void warm_rec_note_uncacheable\(/ { if (!staged) print }
        /^static int stage_of\(/ && !staged { one = 1 }
        /^static NSString \*warm_key\(/ { emit = 1 }
        /^static NSMutableDictionary \*g_warm_dict/ { emit = 0 }
        /^static _Atomic long g_warm_done;/ { emit = 1 }
        /^static uint64_t warm_avail_bytes\(/ { emit = 0 }
        /^(static|extern) int warm_skip_community\(/ { emit = 1 }
        /^static NSArray<NSString \*> \*warm_filter_paths\(/ { emit = 0 }
        /^\/\/ Maximum manifest rows to prewarm upfront/ { emit = 1 }
        /^static nvn_hmap g_warm_seen =/ { emit = 0 }
        /^extern size_t feo_warm_rec_line\(/ { print }
        /^static void warm_rec_note_non_arch_line\(/ { one = 1 }
        /^static NSString \*warm_map_stage\(/ { emit = 1 }
        /^static NvShader \*warm_shader_z\(/ { emit = 0 }
        /^#define WARM_PAIR_WINDOW |^_Static_assert\(sizeof\(pso_skey\) == 512/ { emit = 1 }
        /^static NSArray<WarmTask \*> \*warm_parse_datas\(/ { emit = 0 }
        /^\/\/ Compile-only prewarm task order / { emit = 1 }
        /^static NSArray<WarmTask \*> \*warm_order\(/ { emit = 0; one = 1 }
        /^extern int feo_warm_wait\(/ { print }
        /^int mtl_warm_wait\(/ { one = 1 }
        /^static long warm_prog_done\(|^extern long feo_warm_done\(/ { emit = 1 }
        /^static void warm_prog_end\(/ { emit = 0 }
        /^extern int feo_warm_poll\(|^static void prepare_prebuild\(/ { emit = 1 }
        /^\/\/ ---- The prebuild tool:/ { emit = 0 }
        /^static long pre_warm_lists\(/ { offline = 1 }
        offline && /^    uint64_t t0 = bp_now\(\), built0 = g_pb_built, arch0 = g_pb_archived;/ {
            print "static void offline_jobs(NSArray *tasks, int threads) {"
            emit = 1
        }
        offline && /^    while \(dispatch_group_wait/ {
            print "    (void)t0; (void)built0; (void)arch0;"
            print "    dispatch_group_wait(g, DISPATCH_TIME_FOREVER);"
            print "}"
            offline = emit = 0
        }
        emit || one { print }
        /^}/ { one = 0 }
    ' staged="$2" "$1/nvn_mtl.m" > "$work/entries.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -fobjc-arc -O2 -I"$work" -I"$nvn" -I"$nvn/include" native/checks/metal_late_warm.m "$@"
}
extract "$nvn" 0
compile $san -framework Foundation -o "$work/reference"
extract "$stage" 1
compile -c -o "$work/fixture.o"
nm -uj "$work/fixture.o" > "$work/imports"
for name in feo_warm_begin feo_warm_exceeded feo_warm_parse feo_warm_key_release feo_warm_order feo_warm_rec_line feo_warm_worker feo_warm_poll feo_warm_wait; do
    grep -qx "_$name" "$work/imports"
done
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" -lobjc -lframework=Foundation - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_late_warm.rs"] mod metal_late_warm;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal prewarm parsing, scheduling, recording and memory guards matched 256 varied synthetic rounds'
