#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
cpu=${FEO_CPU:-native}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
gfx=engine/dm/gfx
set --
for api in layout layout_matches record_unsupported queue_note queue_unsupported \
           tex_fields rec_fields open put close load next unload buf_put; do
    set -- "$@" "-Dcap_$api=ref_$api"
done
# Building the pinned unit checks all upstream static assertions about command
# structure sizes and offsets. Its renamed functions are the parity oracle.
clang -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -I"$gfx/nvn/include" "$@" \
    -c "$gfx/nvn/nvn_capture.c" -o "$work/oracle.o"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib native/nvn_capture.rs -o "$work/capture.a"
clang -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -I"$gfx/nvn/include" \
    "$gfx/tests/t_capture.c" "$work/capture.a" -o "$work/upstream"
TMPDIR="$work" "$work/upstream"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/nvn_capture.rs -Clink-arg="$work/capture.a" \
    -Clink-arg="$work/oracle.o" -o "$work/parity"
"$work/parity" "$work"
