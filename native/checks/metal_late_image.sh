#!/bin/sh
# CPU comparison of the pinned and staged renderer's image table walks.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_late_image.XXXXXXXX")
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

# Reuse the pin's registry and descriptor types, publication protocol,
# stamp lists and format helpers on both sides. No Metal device is created.
awk '
    /^enum \{ REG_LOG =/ { printit=1 }
    /^static int reg_read\(/ { end=1 }
    /^typedef struct \{ int ok, view_pkg;/ { printit=1; end=2 }
    /^enum \{ POOL_IDS_MAX =/ { print; getline; print }
    /^static void ids_push\(/ { printit=1 }
    /^static void ids_keep\(/ { end=1 }
    /^static (MTLTextureType ttype|int mtl_pf_dpf|size_t mtl_pf_bytes|MTLPixelFormat img_atomic_pf|MTLTextureUsage tbuf_usage|inline int pool_table_len)\(.*\) \{/ { printit=1; end=1 }
    /^static int (fmt_compressed|fmt_depth|pool_lk|pool_bridge_pair)\(.*\) \{/ { print }
    printit { print }
    end==1 && /^}/ || end==2 && /} treg_t;/ { printit=0; end=0 }
' "$nvn/nvn_mtl.m" > "$work/shared.h"

extract() {
    awk '
        /^#define IMG_POOLS / { emit=1 }
        /^static int img_pool_elem\(/ { emit=0 }
        /^static uint64_t img_pool_gpu\(/ || /} image_owner;$/ { emit=1 }
        /^\/\/ Resolve shader image writes before/ { emit=0 }
        /^static int bcp_img_pool_match\(/ { emit=1 }
        /^static uint64_t image_prepare_one\(/ { emit=0 }
        /^\/\/ Cache of prepared bindless image pool/ { emit=1 }
        /^static void iprep_collect_comp_fams\(/ { emit=0 }
        /^static int \*g_img_prep_ids;/ { emit=1 }
        /^static void image_prepare\(__unsafe_unretained/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/image.h"
}

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    # Instrument the reference with Clang and the port with rustc,
    # keeping a single sanitizer runtime per executable.
    flags=
    if [ "$side" = reference ]; then
        flags=$san
        extract "$nvn"
    else
        extract "$stage"
    fi
    "$cc" -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable -fobjc-arc \
        -I"$work" -I"$nvn" -I"$nvn/include" $flags -c native/checks/metal_late_image.m -o "$work/$side.o"
    if [ "$side" = port ]; then
        nm -uj "$work/port.o" > "$work/imports"
        for name in gpu prepare match; do grep -qx "_feo_image_$name" "$work/imports"; done
        set -- --cfg image_port
    fi
    if [ -n "$san" ]; then
        if [ "$side" = reference ]; then
            rt=$("$cc" -print-resource-dir)/lib/darwin
            set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
        else
            set -- +nightly -Zsanitizer=address -Coverflow-checks=yes "$@"
        fi
    fi
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation native/checks/metal_late_image.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal image tables and shader preparation matched 256 synthetic registration histories'
