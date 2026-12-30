#!/bin/sh
# The compiler callbacks and their output bytes are synthetic. Run in fresh
# processes for each environment because the host caches symbol resolution.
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
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]' ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for unit in hle_glslc hle_bigstack; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$host/$unit.c" -o "$work/$unit.o"
done

run() {
    side=$1
    shift
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/glslc.rs -Clink-arg="$work/hle_bigstack.o" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side.dir"
    (cd "$work/$side.dir" && env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin \
        "$work/$side" >"$work/$side.out" 2>"$work/$side.log") || {
            tail -12 "$work/$side.log" >&2
            exit 1
        }
}
run reference "$@" -Clink-arg="$work/hle_glslc.o"
src="$PWD/native/glslc.rs"
if [ -n "$san" ]; then
    # Keep just the registration table free of ASan redzones, as in registration.h.
    sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" > "$work/glslc.rs"
    src="$work/glslc.rs"
fi
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/glslc.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod glslc;
RS
run rust "$@" -Clink-arg="$work/glslc.a" -Clink-arg=-Wl,-u,_feo_glslc_services
cmp "$work/reference.out" "$work/rust.out"
diff -qr "$work/reference.dir" "$work/rust.dir"
echo 'GLSLC: registration and version ABI, 768 compile calls, concurrent capture and 512 service requests matched C'
