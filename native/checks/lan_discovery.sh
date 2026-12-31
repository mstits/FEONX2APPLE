#!/bin/sh
# The only real Network.framework calls in this comparison manipulate
# in-memory TXT dictionaries. Both sides see the same synthetic callbacks.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
# Prefix all platform operations that could touch a network, the interface
# registry or preferences, and control entropy, timers and the clock.
src=native/lan_discovery.rs
sed -nE 's/^ +fn (nw_[a-z_]+|DNSService[A-Za-z]+|dispatch_source_[a-z_]+|dispatch_resume|dispatch_time|clock_gettime|arc4random|CFBundle[A-Za-z]+|CFPreferences[A-Za-z]+|getifaddrs|freeifaddrs|if_nametoindex)\(.*/\1/p' "$src" |
    grep -v '^nw_txt_record_' > "$work/symbols"
sed 's/.*/#define & mock_&/' "$work/symbols" > "$work/mocks.h"
awk '{print "s/" $1 "/mock_" $1 "/g"}' "$work/symbols" > "$work/replace.sed"
sed -f "$work/replace.sed" "$src" > "$work/lan.rs"
{
    echo '#[path="native/control_path.rs"] mod control_path;'
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/profile.rs"] mod profile;'
    echo '#[path="native/game_profile.rs"] mod game_profile;'
    echo "#[path=\"$work/lan.rs\"] mod lan;"
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/lan.a"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/lan.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/lan_discovery.m "$@" \
        -framework Foundation -framework Network -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -E '^_(nw_(path|browser|listener|connection)|DNSService|getifaddrs|if_nametoindex)'; then
        echo "Unexpected live network imports" >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/$side") \
        > "$work/$side.out" 2> "$work/$side.log" || { tail -20 "$work/$side.log"; exit 1; }
done
cmp "$work/reference.out" "$work/rust.out"
cmp "$work/reference.log" "$work/rust.log"
echo 'LAN discovery matched 256 offline sessions with synthetic routes, DNS-SD, HTTP, timers and access changes'
