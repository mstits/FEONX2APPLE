#!/bin/sh
# No game data or changes to the synced upstream source tree.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
gfx=engine/dm/gfx
cpu=${FEO_CPU:-native}
# Prefix upstream ABI symbols so that the same process can exercise both.
set --
for name in g_nvn_fmt_lut nvn_tex_layout nvn_tex_data_size nvn_tex_storage_class \
            nvn_tex_level_gobs nvn_tex_level_offset nvn_tex_level_tiles nvn_tex_sparse_tiles nvn_tbuf_rows; do
    set -- "$@" "-D$name=ref_$name"
done
clang -mcpu="$cpu" -O2 "$@" -c "$gfx/nvn/nvn_tex.c" -o "$work/reference.o"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib \
    -A dead_code native/layout.rs -o "$work/layout.a"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings native/checks/layout.rs \
    -Clink-arg="$work/reference.o" -o "$work/bench"
"$work/bench"
for test in tests/t_tex_layout tests/t_sparse_layout tex/tests/t_tex; do
    clang -mcpu="$cpu" -O2 -Wall "$gfx/$test.c" "$gfx/tex/nvn_deswizzle.c" "$work/layout.a" -o "$work/test"
    "$work/test" > "$work/log" || { cat "$work/log"; exit 1; }
    tail -1 "$work/log"
done
clang -mcpu="$cpu" -O2 -Wall -fobjc-arc "$gfx/tests/t_tbuf2d.m" "$work/layout.a" \
    -framework Metal -framework Foundation -o "$work/test"
"$work/test" > "$work/log" || { cat "$work/log"; exit 1; }
tail -1 "$work/log"
rustc --edition 2024 --test -Ctarget-cpu="$cpu" -C overflow-checks=yes native/checks/layout_safety.rs -o "$work/safety"
"$work/safety"
