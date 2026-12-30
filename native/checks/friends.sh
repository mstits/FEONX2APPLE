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
        # Match the clang and Rust nightly LLVM versions, e.g. CC=clang-22.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for unit in hle_friends hle_bigstack; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$host/$unit.c" -o "$work/$unit.o"
done
{
    if [ -n "$san" ]; then
        # Keep the section packed as in registration.h. Instrument every handler.
        echo '#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/friends.rs > "$work/friends.rs"
        printf '#[path = "%s/friends.rs"] mod friends;\n' "$work"
    else
        echo '#[path = "native/friends.rs"] mod friends;'
    fi
    echo '#[path = "native/force.rs"] mod force;'
} | rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/friends.a"

# Derive the lookup names from the pinned C declarations. Upstream calls six
# functions directly, so resolve those through the same table as the others.
export FEO_FRIENDS_NAMES="$work/names"
awk '/^HLE_FORCE/ {split($0, a, "\""); name=a[2]}
     match($0,/h_fr_[A-Za-z0-9_]+,/) {
         print substr($0,RSTART+5,RLENGTH-6), name
     }' "$host/hle_friends.c" > "$FEO_FRIENDS_NAMES"
{
    echo '#include "hle.h"'
    awk '{printf "#define NAME_%s \"%s\"\n", $1, $2}' "$FEO_FRIENDS_NAMES"
    cat <<'C'
// The upstream test is single-threaded. Uncontended calls must not yield.
void dm_thread_native_wait(int entering) { (void)entering; abort(); }
#define h_fr_UpInit      ((Result (*)(void *, const void *))hook(NAME_UpInit))
#define h_fr_UpDesc      ((Result (*)(void *, const char *))hook(NAME_UpDesc))
#define h_fr_UpCommit    ((Result (*)(void *))hook(NAME_UpCommit))
#define h_fr_NqInit      ((Result (*)(void *, const void *))hook(NAME_NqInit))
#define h_fr_NqPop       ((Result (*)(void *, void *))hook(NAME_NqPop))
#define h_fr_OpenSession ((Result (*)(const void *))hook(NAME_OpenSession))
C
    sed '/^#include "..\/hle_friends.c"/d' "$host/tests/t_friends.c"
} > "$work/upstream.c"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    "$work/upstream.c" "$work/friends.a" -Wl,-u,_feo_friends_services -o "$work/upstream"
"$work/upstream" > "$work/upstream.log" || { cat "$work/upstream.log"; exit 1; }
tail -1 "$work/upstream.log"

for side in reference rust; do
    input=$work/hle_friends.o
    if [ "$side" = rust ]; then
        input=$work/friends.a
        set -- "$@" -Clink-arg=-Wl,-u,_feo_friends_services
    fi
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/friends.rs -Clink-arg="$work/hle_bigstack.o" \
        -Clink-arg=-Wl,-dead_strip -Clink-arg="$input" -o "$work/$side"
    "$work/$side" "$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Friends service matched 51 registrations, 256 ordinary and 256 guarded trials, and 2,048 concurrent calls'
echo 'Friends events passed 400 contended bindings with balanced guest scheduler waits'
