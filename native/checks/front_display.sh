#!/bin/sh
# Match traces from the pinned screen handlers and the Rust implementation.
# Core Graphics, the clock and dispatch queue are doubles on both sides.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-display.XXXXXXXX")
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
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_display.rs -o "$work/display.a"
sed -n 's/ static void hdr_menu_log(const char [*]why);//
        /^static _Atomic int g_screen_fps;/,/^static int g_match_recheck;/p
        /^static double mode_hz(/,/^void front_screen_match(/p
        /^void front_screen_match(/,/^}/ { /^void front_screen_match(/!p; }' \
        "$host/front_mac.m" > "$work/display.inc"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE -Wno-unused-variable; else set -- "$work/display.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/front_display.m "$@" \
        -framework Foundation -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -E ' _(CG(Display|MainDisplay|BeginDisplay|ConfigureDisplay|CompleteDisplay|CancelDisplay)|CACurrentMediaTime|dispatch_(async|after|time))'; then
        echo 'Unexpected live display, clock or dispatch import' >&2; exit 1
    fi
    mkdir "$work/$side-home"
    for policy in auto:bad 1:1 0:0 auto:auto; do
        (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" \
            DM_SCREEN_MATCH="${policy%:*}" DM_MAC_COMPOSITED="${policy#*:}" "$work/$side") >> "$work/$side.out"
    done
done
cmp "$work/reference.out" "$work/rust.out"
test "$(grep -c '^trial ' "$work/rust.out")" -eq 1024
for marker in 'nested notification' 'screen at its own' 'took the switch back' 'keeps its mode' \
              'could not be switched' 'back at' 'cancel' 'opaque 0' 'opaque 1'; do
    grep -q "$marker" "$work/rust.out" || { echo "Missing display coverage for $marker" >&2; exit 1; }
done
echo 'Mac display matched 1,024 simulated fullscreen sessions, including rotated HiDPI, VRR, rollback, delayed updates and reentrant notifications'
