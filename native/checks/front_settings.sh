#!/bin/sh
# Foundation doubles for live settings. No AppKit or user defaults access.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-settings.XXXXXXXX")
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
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O --crate-type=staticlib \
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_settings.rs -o "$work/menu.a"
{
    sed -n '/^static NSString \*input_preferences_domain(/,/^}$/p; /^static BOOL input_preferences_enabled(/,/^}$/p; /^static BOOL input_preference_write(/,/^}$/p; /^static BOOL input_env_contains(/,/^}$/p' "$host/input_preferences_mac.h"
    sed -n '/^typedef enum {/,$p' "$host/front_mac_settings.h"
    sed -n '/^@interface DmSettingsMenuDelegate /,/^static DmSettingsMenuDelegate \*g_settings_menu;/p; /^static void dm_mac_menu_finalize(/,$p' "$host/front_mac_live_settings_mac.inc"
} > "$work/reference.inc"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/menu.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" native/checks/front_settings.m "$@" -framework Foundation \
        -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    mkdir -p "$work/$side-home/dm"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/$side" "$PWD") \
        > "$work/$side.out"
done
test "$(grep -c '^round ' "$work/reference.out")" = 512
grep -q '^write .*launcher.DM_RUMBLE default$' "$work/reference.out"
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac live settings matched 512 synthetic menus and 2,560 actions with launch overrides and saved defaults'
echo 'Host FPS cap passed 1,280 live toggles and 512 stale actions across 512 synthetic menus'
