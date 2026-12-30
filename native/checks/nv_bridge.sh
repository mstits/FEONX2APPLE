#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
for unit in gfx/hle_nv host/hle_nvdrv host/hle_bigstack; do
    clang -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Iengine/dm/host \
        -c "engine/dm/$unit.c" -o "$work/${unit##*/}.o"
done
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/bridge.a" <<'RS'
#[path = "native/force.rs"] mod force;
#[path = "native/nv_bridge.rs"] mod nv_bridge;
RS
build() {
    testname=$1
    shift
    rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/nv_bridge.rs -Clink-arg="$work/hle_bigstack.o" \
        -Clink-arg=-Wl,-dead_strip "$@" -o "$work/$testname"
    "$work/$testname" >"$work/$testname.out" 2>"$work/$testname.log" || {
        tail -10 "$work/$testname.log"
        exit 1
    }
}
build oracle -Clink-arg="$work/hle_nv.o" -Clink-arg="$work/hle_nvdrv.o"
build native -Clink-arg=-Wl,-u,_feo_nv_services -Clink-arg="$work/bridge.a"
cmp "$work/oracle.out" "$work/native.out"
cmp "$work/oracle.log" "$work/native.log"
echo 'NV services: 14 registered functions, 200 regular and 200 guarded stack trials matched C'
