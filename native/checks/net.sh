#!/bin/sh
# Differential BSD/NIFM service calls. No socket, TLS or resolver backend is linked.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/net.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
src=$PWD/native/net.rs
san=
feature=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        # Use LLVM Clang matching Rust nightly as described in native/README.md.
        # The Mach-O service table must stay contiguous without redzones.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" >"$work/net.rs"
        src=$work/net.rs
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Namespace the pinned exports, put their handlers in a separate Mach-O
# section and let Rust supply the scheduler and lifecycle callbacks.
{
    sed -nE 's/^[a-z0-9_]+ (dm_(sk|nifm)_[a-z_]+)\(.*/#define \1 ref_\1/p' "$host/hle_net.h"
    echo '#define dm_net_teardown ref_dm_net_teardown'
    echo '#define dm_net_wake_teardown ref_dm_net_wake_teardown'
} >"$work/prefix.h"
sed 's/"swforce"/"swref"/g' "$host/hle.h" >"$work/hle.h"
sed -E '/^__attribute__\(\(weak\)\)/s/^__attribute__\(\(weak\)\) (.*) \{.*$/\1;/' \
    "$host/hle_net.c" >"$work/hle_net.c"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -include "$work/prefix.h" -c "$work/hle_net.c" -o "$work/reference.o"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -c "$host/hle_bigstack.c" -o "$work/stack.o"

rustc "$@" --edition=2024 -Dwarnings -Ctarget-cpu="$cpu" -O -Cpanic=abort \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/net.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod net;
RS
rustc "$@" --edition=2024 -Dwarnings -Ctarget-cpu="$cpu" -O -Cpanic=abort \
    native/checks/net.rs -Clink-arg="$work/stack.o" -Clink-arg="$work/reference.o" \
    -Clink-arg="$work/net.a" -Clink-arg=-Wl,-dead_strip,-u,_feo_net_services -o "$work/check"
"$work/check"
