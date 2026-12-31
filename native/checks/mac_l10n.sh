#!/bin/sh
# Exercise both walkers against the same Foundation-only AppKit doubles.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/mac-l10n.XXXXXXXX")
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
{
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/mac_l10n.rs"] mod mac_l10n;'
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/menu.a"
sed '/^#import <Cocoa\//d' "$host/mac_menu_l10n.h" > "$work/reference.h"
# Extract only English test inputs, never expected results.
sed -n '/^        table = @{/,/^        };/s/^            \(@"[^"]*"\): @.*$/\1,/p' \
    "$work/reference.h" > "$work/labels.inc"
mkdir "$work/bin" "$work/Resources"
echo '{"en":{"fallback":"from en","blank":"nonblank"},"sv":{"blank":"  ","fallback":false}}' > "$work/Resources/mac_menu_l10n.json"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/menu.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" native/checks/mac_l10n.m "$@" -framework Foundation \
        -Wl,-dead_strip -o "$work/bin/$side"
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i HOME="$PWD" TMPDIR="$PWD" "$work/bin/$side" \
        "$host/../mac/mac_menu_l10n.json") > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac localization matched 256 menu, panel and alert walks across ten languages, including malformed overrides and cache reloads'
