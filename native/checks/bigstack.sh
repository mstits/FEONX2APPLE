#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
export LC_ALL=C
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Select a Clang matching nightly rustc using CC.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

"$cc" -mcpu="$cpu" -I"$host" -O2 $san -Wall -Werror -Wno-unused-function \
    -c "$host/hle_bigstack.c" -o "$work/reference.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 \
    --crate-type=staticlib -Dwarnings -O native/bigstack.rs -o "$work/native.a"

for side in reference native; do
    if [ "$side" = reference ]; then
        input=$work/reference.o
    else
        input=$work/native.a
    fi
    # The upstream fixture has weak pass-through entries in hle.h. Pull
    # in the real implementation explicitly, including on a dead-strip link.
    "$cc" -O1 -mcpu="$cpu" -I"$host" $san -Wall -Werror -Wno-unused-function \
        "$host/tests/t_bigstack.c" "$input" -Wl,-dead_strip,-u,_dm_bigstack_top \
        -o "$work/upstream"
    "$work/upstream" > "$work/$side.out"
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/bigstack.rs -Clink-arg=-Wl,-dead_strip -Clink-arg="$input" \
        -o "$work/$side-trials"
    "$work/$side-trials" 2>"$work/$side.log" || { tail -24 "$work/$side.log"; exit 1; }
    # Line order is scheduler-dependent. Every line must still be complete.
    test "$(wc -l < "$work/$side.log")" -eq 512
    sort "$work/$side.log" > "$work/$side.sorted"
done
"$work/native-trials" --retirement
cmp "$work/reference.out" "$work/native.out"
cmp "$work/reference.sorted" "$work/native.sorted"
cat "$work/native.out"
echo 'Eight workers passed 512 direct and guarded calls with matching variadic logs'
