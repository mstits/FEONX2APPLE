#!/bin/sh
# Compare startup and notification logs against a synthetic process and clock.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-power.XXXXXXXX")
trap 'rm -r "$work"' EXIT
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
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 \
    native/checks/front_power.rs -o "$work/power.a"

sed -n '/^static void mac_power_observe(void) {$/,/^}$/p' "$host/front_mac.m" > "$work/reference.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/power.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" native/checks/front_power.m "$@" -framework Foundation \
        -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -q '_clock_gettime_nsec_np'; then
        echo 'Unexpected system clock import' >&2
        exit 1
    fi
    for run in 0 1 2 3 4 5 6 7; do
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" "$run"
    done > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac power observers matched 8 synthetic launches and 512 pairs of thermal and power notifications'
