#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
src=native/checks/sdk_init.rs
case ${FEO_SANITIZER:-} in
    "") flags=; toolchain=; feature= ;;
    address)
        # Match registration.h. A redzone on the table would be mistaken
        # for extra entries. Leave its handlers and strings instrumented.
        mkdir "$work/checks"
        src="$work/checks/sdk_init.rs"
        cp native/checks/sdk_init.rs "$src"
        cp native/force.rs "$work/"
        sed 's/^#\[unsafe(link_section/#[sanitize(address = "off")]\n&/' \
            native/sdk_init.rs > "$work/sdk_init.rs"
        flags=-fsanitize=address
        toolchain='+nightly -Zsanitizer=address'
        feature='-Zcrate-attr=feature(sanitize)' ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for unit in hle_sdkinit hle_bigstack; do
    "${CC:-clang}" $flags -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Iengine/dm/host \
        -c "engine/dm/host/$unit.c" -o "$work/$unit.o"
done
build() {
    name=$1
    shift
    rustc $toolchain --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings \
        "$src" -Clink-arg="$work/hle_bigstack.o" \
        -Clink-arg=-Wl,-dead_strip "$@" -o "$work/$name"
    "$work/$name" >"$work/$name.out" 2>"$work/$name.log" || {
        tail -10 "$work/$name.log" >&2
        exit 1
    }
}
build reference -Clink-arg="$work/hle_sdkinit.o"
build port $feature --cfg rust_port -Clink-arg=-Wl,-u,_feo_init_services
cmp "$work/reference.out" "$work/port.out"
cmp "$work/reference.log" "$work/port.log"
test "$(wc -l < "$work/port.log")" -eq 2800
echo 'SDK startup: 7 registrations and 200 ordinary and guarded stack rounds matched C'
