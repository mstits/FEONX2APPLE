#!/bin/sh
# No network backend or real devices are linked into either test.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
src=$PWD/native/offline.rs
set --
feature=
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Use Clang matching Rust nightly. Keep only the contiguous Mach-O
        # table free of redzones, as in the engine's registration.h.
        san=-fsanitize=address
        feature='#![feature(sanitize)]'
        set -- +nightly -Zsanitizer=address
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" > "$work/offline.rs"
        src=$work/offline.rs
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Preserve all original handlers but put the reference registrations in a
# separate section of the same executable, so calls can use identical buffers.
for file in hle.h hle_offline.c; do
    sed 's/"swforce"/"swref"/g' "$host/$file" > "$work/$file"
done
for input in "$work/hle_offline.c" "$host/hle_bigstack.c"; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$input" -o "$work/$(basename "$input").o"
done
rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/offline.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod offline;
RS
rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    native/checks/offline.rs -Clink-arg="$work/hle_bigstack.c.o" \
    -Clink-arg="$work/hle_offline.c.o" -Clink-arg="$work/offline.a" \
    -Clink-arg=-Wl,-dead_strip,-u,_feo_offline_services -o "$work/check"
"$work/check" 2>"$work/output" || { tail -12 "$work/output"; exit 1; }
# Each log-producing guest call runs in the two implementations in succession.
awk 'NR%2 {line=$0; next} $0!=line {print line; print; bad=1; exit}
    END {exit (bad || NR!=4096)}' "$work/output"

# Upstream's fixture resolves the SDK names through the real swforce table.
sed 's@^#include "../hle_offline.c"@#include <hle.h>\
#include <hle_net.h>\
#include <net_socket.h>@' "$host/tests/t_server_environment.c" > "$work/server.c"
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fsanitize=address,undefined -fno-sanitize-recover=all -fno-sanitize-link-runtime \
        "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi
"$cc" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function -I"$host" \
    "$work/server.c" "$work/offline.a" -Wl,-dead_strip,-u,_feo_offline_services \
    "$@" -o "$work/server"
"$work/server"
