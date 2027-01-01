#!/bin/sh
# Exercise the pinned delegate and Rust side by side against in-memory entries.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-catalog.XXXXXXXX")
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
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O --crate-type=staticlib \
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_catalog.rs -o "$work/catalog.a"

sed -n '/^@interface DmAmiiboMenuDelegate /,/^static DmAmiiboMenuDelegate \*g_amiibo_menu;/p' \
    "$host/front_mac.m" > "$work/delegate.inc"
sed -n '/^        if (dm_game_imports("_ZN2nn3nfp")) {/,/^        }/p' \
    "$host/front_mac.m" > "$work/registration.inc"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
    -I"$work" native/checks/front_catalog.m "$work/catalog.a" \
    -framework Foundation -Wl,-dead_strip -o "$work/check"
if otool -L "$work/check" | grep -q '/AppKit.framework/'; then
    echo 'Unexpected live AppKit dependency in catalog check' >&2
    exit 1
fi
if nm -u "$work/check" | grep -E '(^|[[:space:]])_(dm_amiibo|CFPreferences|OBJC_CLASS_\$_NS(FileManager|OpenPanel))'; then
    echo 'Unexpected filesystem, preferences or reader dependency' >&2
    exit 1
fi
(cd "$work" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/check")
