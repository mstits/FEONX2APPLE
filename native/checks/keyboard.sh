#!/bin/sh
# There is no window in either executable. Synthetic callbacks stand in for
# the front end and the guest SDK, and only the keyboard registration is linked.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
feature=
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Choose a Clang matching nightly Rust's LLVM for the mixed ASan run.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]' ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for unit in hle_swkbd hle_bigstack; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$host/$unit.c" -o "$work/$unit.o"
done
# Match calls by the corresponding C function name, independently of order.
export FEO_KEYBOARD_NAMES="$work/names"
awk '/^(HLE_FORCE|IKB_IGNORE(_CB)?)\(/ {split($0, fields, "\""); name=fields[2]}
     match($0,/h_(swkbd|ikb)_[A-Za-z0-9_]+[,)]/) {
        id = substr($0,RSTART,RLENGTH-1)
        sub(/^h_(swkbd|ikb)_/,"",id)
        print id, name
     }' "$host/hle_swkbd.c" >"$FEO_KEYBOARD_NAMES"
test "$(wc -l <"$FEO_KEYBOARD_NAMES")" -eq 31
isolated() {
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$@" 2>"$work/log" || {
        tail -20 "$work/log" >&2
        exit 1
    }
}
compare() {
    side=$1
    shift
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
        native/checks/keyboard.rs -Clink-arg="$work/hle_bigstack.o" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    isolated "$work/$side" >"$work/$side.out"
    isolated DM_KBD='Abπ🌊' "$work/$side" >>"$work/$side.out"
}
compare reference "$@" -Clink-arg="$work/hle_swkbd.o"
src="$PWD/native/keyboard.rs"
if [ -n "$san" ]; then
    # As in registration.h, omit redzones only for the contiguous section.
    sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" >"$work/keyboard.rs"
    src="$work/keyboard.rs"
fi
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/keyboard.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod keyboard;
RS
compare rust "$@" --cfg feo_keyboard -Clink-arg="$work/keyboard.a" -Clink-arg=-Wl,-u,_feo_keyboard_services
cmp "$work/reference.out" "$work/rust.out"
echo 'Keyboard matched all 31 registrations and 256 ordinary and 256 guarded trials each with scripted and simulated input'
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    "$host/tests/t_swkbd.c" "$work/keyboard.a" -Wl,-u,_feo_keyboard_services -o "$work/upstream"
isolated "$work/upstream" >"$work/upstream.out"
tail -1 "$work/upstream.out"
