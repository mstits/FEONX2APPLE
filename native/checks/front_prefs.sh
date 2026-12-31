#!/bin/sh
# Compare the live settings helpers without AppKit or access to user preferences.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-prefs.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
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
    native/checks/front_prefs.rs -o "$work/prefs.a"

# Keep the pinned localization core and preference functions used by settings.
sed '/^#import <Cocoa/d; /^\/\/ ---------- Runtime localization/,$d' \
    "$host/mac_menu_l10n.h" > "$work/pref_strings.h"
{
    sed -n '/^static NSString \*input_preferences_domain(/,/^}$/p
        /^static BOOL input_preferences_enabled(/,/^}$/p
        /^static BOOL input_preference_write(/,/^}$/p
        /^static BOOL input_env_contains(/,/^}$/p' "$host/input_preferences_mac.h"
    sed '/^#/d' "$host/front_mac_settings.h"
} > "$work/reference.h"

for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/prefs.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" -I"$host" native/checks/front_prefs.m "$@" \
        -framework Foundation -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -q '_CFPreferences'; then
        echo "Unexpected preferences import" >&2
        exit 1
    fi
    mkdir -p "$work/$side-home/dm"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" DM_MAC_MENU_LANG=en \
        DM_MAC_MENU_L10N="$PWD/missing.json" "$work/$side") > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac settings matched 320 synthetic lock, subtitle, launcher and preference scenarios'
