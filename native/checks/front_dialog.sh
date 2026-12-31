#!/bin/sh
# Both executables use real Foundation strings, dispatch queues and observers
# with mock AppKit classes. No UI or window session is involved.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-dialog.XXXXXXXX")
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
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_dialog.rs -o "$work/dialog.a"
for h in user_select_mac err_dialog_mac modal_alert_mac front_text_apple; do
    sed '/^#import <Cocoa\//d' "$host/$h.h" > "$work/$h.h"
done
sed -n '/^int front_user_select(/,/^#include "front_mac_live_settings_mac.inc"/{ /^#include /!p; }' \
    "$host/front_mac.m" > "$work/reference.inc"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/dialog.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" -I"$host" native/checks/front_dialog.m "$@" -framework Foundation \
        -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side-home"
    (cd "$work/$side-home"
        export HOME="$PWD" TMPDIR="$PWD"
        "$work/$side"
        # Each GPU session exits via the real terminal branch. Alternate
        # normal and fullscreen windows. Case 255 withholds the notification.
        gpu=0
        while [ "$gpu" -lt 256 ]; do
            status=0
            "$work/$side" "$gpu" || status=$?
            test "$status" = 70
            gpu=$((gpu + 1))
        done
    ) > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac applets matched 512 simulated dialog and fullscreen sessions and 256 GPU loss sessions including timeout'
