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
fixture=$PWD/native/checks/net.c
san=
feature=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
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

# Namespace the C exports. Replace weak defaults with the fixture's scheduler
# and SSL lifecycle counters. The original declarations type every guest call.
{
    sed -nE 's/^[a-z0-9_]+ (dm_(sk|nifm)_[a-z_]+)\(.*/#define \1 ref_\1/p' "$host/hle_net.h"
    echo '#define dm_net_teardown ref_dm_net_teardown'
    echo '#define dm_net_wake_teardown ref_dm_net_wake_teardown'
} >"$work/prefix.h"
{
    cat "$work/prefix.h"
    sed -E '/^__attribute__\(\(weak\)\)/s/^__attribute__\(\(weak\)\) (.*) \{.*$/\1;/' "$host/hle_net.c"
    awk '{print "#undef", $2}' "$work/prefix.h"
    cat "$host/hle_net.h"
    echo 'void dm_net_teardown(void); void dm_net_wake_teardown(void);'
} >"$work/reference.h"
awk '/^(HLE_FORCE|SKF|SSF)\(/ {
    sub(/^HLE_FORCE\("[^"]+", *"[^"]+", *[^,]+, */, "")
    sub(/^(SKF|SSF)\("[^"]+", */, "")
    sub(/,.*/, "")
    print "SERVICE(" n++ ", " $0 ")"
} END {if(n!=85)exit 1}' "$host/hle_net.c" >"$work/services.h"

for source in "$host/hle_bigstack.c" "$fixture"; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" -I"$work" \
        -c "$source" -o "$work/$(basename "$source").o"
done
rustc "$@" --edition 2024 -Dwarnings -Ctarget-cpu="$cpu" -O -Cpanic=abort - \
    -Clink-arg="$work/hle_bigstack.c.o" -Clink-arg="$work/net.c.o" \
    -Clink-arg=-Wl,-u,_feo_net_services -o "$work/check" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod net;
unsafe extern "C" { fn compare_services(); }
fn main() { unsafe { compare_services() }; }
RS
"$work/check"
