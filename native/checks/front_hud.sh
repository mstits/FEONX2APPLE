#!/bin/sh
# Compare live Metal HUD and frame counter behavior without a display or device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-hud.XXXXXXXX")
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
    native/checks/front_hud.rs -o "$work/hud.a"
settings="$host/front_mac_live_settings_mac.inc"
sed -n '/^static void dm_mac_hud_env_init(/,/^@interface DmSettingsMenuDelegate /{ /^@interface DmSettingsMenuDelegate /!p; }' \
    "$settings" > "$work/reference.h"
sed -n '/^__attribute__((constructor)) static void hud_env(/p' "$host/front_mac.m" >> "$work/reference.h"
sed -n '/^    g_hud_on = next;/,/^    if (g_layer) g_layer.developerHUDProperties/p' "$settings" > "$work/set_hud.inc"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/hud.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" -iquote "$host" native/checks/front_hud.m "$@" \
        -framework Foundation -Wl,-dead_strip -o "$work/$side"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_WINDOW=1 "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac Metal HUD and FPS overlay matched 625 synthetic settings, window and timer sessions'
