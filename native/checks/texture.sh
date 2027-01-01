#!/bin/sh
# Run from a checkout after syncing the pinned engine.
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
gfx=engine/dm/gfx
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
# For optional ASan/UBSan checks, set CC to clang matching nightly Rust (e.g. llvm@22).
if [ "${FEO_SANITIZE:-0}" = 1 ]; then
    set -- +nightly -Zsanitizer=address -Coverflow-checks=yes -Cdebug-assertions=yes
    san="-fsanitize=address,undefined"
else
    set --
    san=""
fi
rustc "$@" --edition 2024 --crate-type staticlib -C panic=abort -C target-cpu="$cpu" -C opt-level=3 native/checks/texture_host.rs -o "$tmp/libtex.a"
for test in "$gfx/tex/tests/t_tex.c" "$gfx/tests/t_sparse_layout.c"; do
    "$cc" $san -O2 -mcpu="$cpu" -Wall "$test" "$tmp/libtex.a" -o "$tmp/test"
    "$tmp/test" > "$tmp/log" || { cat "$tmp/log"; exit 1; }
    tail -1 "$tmp/log"
done
# Compile the unmodified C transfer and layout together under distinct names.
# This measures the full call on each side, including geometry setup.
set --
for fn in g_nvn_fmt_lut nvn_tex_layout nvn_tex_data_size nvn_tex_storage_class \
          nvn_tex_level_gobs nvn_tex_level_offset nvn_tex_level_tiles nvn_tex_sparse_tiles nvn_tbuf_rows \
          nvn_bl_offset nvn_swizzle nvn_deswizzle nvn_deswizzle_from nvn_deswizzle_geom nvn_deswizzle_region nvn_deswizzle_pick nvn_deswizzle_tile nvn_deswizzle_tile_3d nvn_deswizzle_visit; do
    set -- "$@" "-D$fn=ref_$fn"
done
"$cc" $san -O2 -mcpu="$cpu" "$@" -c "$gfx/nvn/nvn_tex.c" -o "$tmp/ref-layout.o"
"$cc" $san -O2 -mcpu="$cpu" "$@" -c "$gfx/tex/nvn_deswizzle.c" -o "$tmp/reference.o"
set --
if [ "${FEO_SANITIZE:-0}" = 1 ]; then
    # rustc uses -nodefaultlibs. Explicitly link the same Clang sanitizer
    # runtime that instruments the reference objects and the fixtures above.
    rt=$("$cc" --print-resource-dir)/lib/darwin
    set -- +nightly -Zsanitizer=address -Coverflow-checks=yes -Cdebug-assertions=yes \
        -Zexternal-clangrt -Clinker="$cc" -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" \
        -Clink-arg="-Wl,-rpath,$rt"
fi
rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings native/checks/texture.rs \
    -Clink-arg="$tmp/reference.o" -Clink-arg="$tmp/ref-layout.o" -o "$tmp/bench"
"$tmp/bench"

# Optional paired stand-in sampling against pinned C and the local pre-change
# Rust revision. Only the benchmark needs this commit in the Git object store.
if [ "${FEO_BENCH:-0}" = 1 ]; then
    rev=627a56976c7cb0a8c984a812768d6c9a852896b0
    mkdir "$tmp/old"
    for part in layout texture metal; do
        git --no-replace-objects cat-file blob "$rev:native/$part.rs" >"$tmp/$part.rs"
        sed 's/nvn_/old_nvn_/g;s/feo_metal_plan/old_feo_metal_plan/g' \
            "$tmp/$part.rs" >"$tmp/old/$part.rs"
    done
    printf '%s\n' 'mod layout; mod texture;' >"$tmp/old/baseline.rs"
    rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 \
        --crate-type lib --emit=obj "$tmp/old/baseline.rs" -o "$tmp/old.o"
    rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 \
        -Dwarnings native/checks/texture_bench.rs -Clink-arg="$tmp/old.o" \
        -Clink-arg="$tmp/reference.o" -Clink-arg="$tmp/ref-layout.o" -o "$tmp/paired"
    "$tmp/paired"
fi
