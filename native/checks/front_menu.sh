#!/bin/sh
# Compare the startup menu with the pinned Objective-C implementation.
# All menu objects are Foundation doubles. No AppKit or preferences access.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-menu.XXXXXXXX")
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
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_menu.rs -o "$work/menu.a"

# Use the same two submenu boundaries as the host adapter. Vary how many
# placeholder entries they insert so an absolute insertion index would fail.
{
    sed -n '/^        \/\/ Main menu:/,/^        \[app addItemWithTitle:/p' "$host/front_mac.m"
    echo '        feo_front_extra_menus(bar);'
    sed -n '/^        \[\[bar addItemWithTitle:@"Window"/,/^        mute_item.state =/p' "$host/front_mac.m"
    echo '        install_hdr_menu(wm);'
    sed -n '/^        NSMenu \*controls = /,/^        NSApp.mainMenu = bar;/p' "$host/front_mac.m"
} > "$work/reference.inc"

for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/menu.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc \
        -I"$host" -I"$work" native/checks/front_menu.m "$@" \
        -framework Foundation -Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/$side") \
        > "$work/$side.out"
done
test "$(grep -c '^round ' "$work/reference.out")" = 768
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac main menu matched 768 synthetic installations, including shortcut routing, locked items and target lifetime'
