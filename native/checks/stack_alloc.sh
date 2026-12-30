#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Instrument both sides with matching LLVM versions (e.g. CC=clang-22).
        # Exclude only the registration array's padding as in registration.h.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

for unit in hle_stack_alloc hle_bigstack; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$host/$unit.c" -o "$work/$unit.o"
done
{
    if [ -n "$san" ]; then
        echo '#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/stack_alloc.rs > "$work/stack_alloc.rs"
        printf '#[path = "%s/stack_alloc.rs"] mod stack_alloc;\n' "$work"
    else
        echo '#[path = "native/stack_alloc.rs"] mod stack_alloc;'
    fi
    echo '#[path = "native/force.rs"] mod force;'
} | rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/stack.a"

# t_stack_alloc includes the C unit to access its file-local registration
# symbols. Point its original assertions at the corresponding Rust records.
{
    echo '#include "hle.h"'
    echo 'extern const hle_force_ent feo_stack_services[6];'
    i=0
    for fn in ctor_c1 ctor_c2 base_ctor alloc_v1 alloc_v2 alloc_v3; do
        echo "#define hle_force_h_asa_$fn feo_stack_services[$i]"
        i=$((i+1))
    done
    sed '/^#include "..\/hle_stack_alloc.c"/d' "$host/tests/t_stack_alloc.c"
} > "$work/upstream.c"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    "$work/upstream.c" "$work/stack.a" "$work/hle_bigstack.o" -o "$work/upstream"
"$work/upstream"

for side in reference rust; do
    input=$work/hle_stack_alloc.o
    if [ "$side" = rust ]; then
        input=$work/stack.a
        set -- "$@" -Clink-arg=-Wl,-u,_feo_stack_services
    fi
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/stack_alloc.rs -Clink-arg="$work/hle_bigstack.o" \
        -Clink-arg=-Wl,-dead_strip -Clink-arg="$input" -o "$work/$side"
    "$work/$side" >"$work/$side.out" 2>"$work/$side.log" || {
        tail -15 "$work/$side.log"
        exit 1
    }
done
cmp "$work/reference.out" "$work/rust.out"
cmp "$work/reference.log" "$work/rust.log"
echo 'Stack allocator: six registrations, 512 SDK trials and 2,048 concurrent calls matched C'
