#!/bin/sh
# Compare the two front ends using a private bundle and Foundation-only controls.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-hdr.XXXXXXXX")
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
    native/checks/front_hdr.rs -o "$work/hdr.a"

# Share only the HDR policy. Compare the Rust preference path to the pinned helpers.
{
    sed -n '/^int mtl_hdr_mode_shown(/,/^}$/p' "$host/../gfx/nvn/nvn_mtl.m"
    echo '#ifdef REFERENCE'
    sed -n '/^static NSString \*input_preferences_domain(/,/^}$/p; /^static BOOL input_preferences_enabled(/,/^}$/p; /^static BOOL input_preference_write(/,/^}$/p' "$host/input_preferences_mac.h"
    sed -n '/^static inline NSArray<NSDictionary \*> \*dm_mac_launcher_json_rows(/,/^}$/p; /^static inline BOOL dm_mac_setting_persist_choice(/,/^}$/p' "$host/front_mac_settings.h"
    echo '#endif'
} > "$work/shared.h"
{
    sed '/^#import/d; /^#pragma/d' "$host/front_hdr_apple.h"
    sed -n '/^void mtl_present_edr(/,/^static double mode_hz(/ { /^static double mode_hz(/!p; }' "$host/front_mac.m"
    sed -n '/^static void dm_mac_hdr_save_choice(/,/^}$/p' "$host/front_mac_live_settings_mac.inc"
} > "$work/reference.h"
sed -n '/^        {   \/\/ HDR (DmHdrMenu above)/,/^        }$/p' "$host/front_mac.m" > "$work/install.inc"

for side in reference rust; do
    bin="$work/$side.app/Contents/MacOS"
    mkdir -p "$bin" "$bin/../Resources/dm" "$work/$side-home"
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/hdr.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" -iquote "$host" native/checks/front_hdr.m "$@" \
        -framework Foundation -framework CoreGraphics -Wl,-dead_strip -o "$bin/test"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$bin/test" \
        "$work/$side.app/Contents/Resources/dm/launcher.json") > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac HDR and mute matched 320 synthetic screen, layer, menu and preference scenarios'
