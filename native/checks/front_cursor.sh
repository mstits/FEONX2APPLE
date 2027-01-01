#!/bin/sh
# Compare cursor behavior using the SDK event masks, a private clock and
# copied blocks. Neither executable links AppKit or touches the real cursor.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-cursor.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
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
    native/checks/front_cursor.rs -o "$work/cursor.a"

front=engine/dm/host/front_mac.m
sed -n '/^        const char \*ch = getenv("DM_CURSOR_HIDE")/,/^        if (start_hidden) /p' "$front" > "$work/prepare.h"
sed -n '/^        \/\/ The pointer hides after DM_CURSOR_HIDE/,/^        }$/p' "$front" > "$work/install.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/cursor.a"; fi
    "$cc" -O2 -mcpu="$cpu" $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" native/checks/front_cursor.m "$@" \
        -framework Foundation -Wl,-dead_strip -o "$work/$side"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" > "$work/$side.out"
done
test "$(grep -c '^session ' "$work/reference.out")" = 512
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac cursor matched 512 synthetic launch, pointer, idle and focus sessions'
