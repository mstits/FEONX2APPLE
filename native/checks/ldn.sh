#!/bin/sh
# Record both service tables against a synthetic clock and scripted transports.
# No system socket functions are reachable from either implementation.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/ldn.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
src=$PWD/native/ldn.rs
fixture=$PWD/native/checks/ldn.c
feature=
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" >"$work/asan.rs"
        src=$work/asan.rs
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Route both sides to the same fixture symbols without interposing on libc.
calls='socket fcntl setsockopt getsockopt bind listen accept connect getsockname close shutdown send recv sendmsg sendto recvfrom poll pipe read write arc4random_buf gettimeofday'
echo '/^unsafe extern "C" {$/,/^}$/ {' >"$work/mock.sed"
for call in $calls; do
    echo "extern __typeof__($call) fixture_$call;" >>"$work/mock.h"
    echo "#define $call fixture_$call" >>"$work/mock.h"
    echo "#undef $call" >>"$work/restore.h"
    printf '/^    fn %s(/i\\\n    #[link_name = "fixture_%s"]\n' "$call" "$call" >>"$work/mock.sed"
done
echo '}' >>"$work/mock.sed"
sed -f "$work/mock.sed" "$src" >"$work/candidate.rs"
test "$(grep -c 'link_name = "fixture_' "$work/candidate.rs")" = 22
sed -nE 's/^.*[ ,](h_ldn_[A-Za-z0-9_]+), .*/\1/p' "$host/hle_ldn.c" |
    tee "$work/services.txt" |
    awk '{print "SERVICE(" n++ ", " $0 ")"} END {if(n!=29)exit 1}' >"$work/services.h"
for source in "$host/hle_bigstack.c" "$fixture"; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -DDM_GAME_PROFILE_IMPL \
        -I"$host" -I"$work" -c "$source" -o "$work/$(basename "$source").o"
done
# Reject a missed remapping before executing the test.
nm -u "$work/ldn.c.o" >"$work/imports"
# The pin's control-file reader uses the real close() for synthetic.bin.
for call in $calls; do
    [ "$call" != close ] || continue
    if grep -Eq "(^|[[:space:]])_${call}($|[$])" "$work/imports"; then
        echo "unmocked reference import: $call" >&2
        exit 1
    fi
done
LDN_SERVICES="$work/services.txt" rustc "$@" --edition 2024 -Dwarnings -Ctarget-cpu="$cpu" -O -Cpanic=abort - \
    -Clink-arg="$work/hle_bigstack.c.o" -Clink-arg="$work/ldn.c.o" \
    -Clink-arg=-Wl,-u,_feo_ldn_services -o "$work/check" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$PWD/native/control_path.rs"] mod control_path;
#[path="$PWD/native/profile.rs"] mod profile;
#[path="$PWD/native/game_profile.rs"] mod game_profile;
#[path="$work/candidate.rs"] mod ldn;
#[path="$PWD/native/checks/ldn.rs"] mod scenario;
fn main() {scenario::run();}
RS
# LocalCommunicationId[0] at offset 0x30b0 in the synthetic control file.
printf "LOCAL_ID" | dd of="$work/synthetic.bin" bs=1 seek=12464 2>/dev/null
env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" \
    DM_CONTROL_NACP="$work/missing" SYNTHETIC_CONTROL="$work/synthetic.bin" \
    "$work/check" 2>"$work/check.log" || { tail -25 "$work/check.log" >&2; exit 1; }
