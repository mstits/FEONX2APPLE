#!/bin/sh
# Compare the pinned Home, focus and launcher callbacks to the Rust host.
# The private notification center, controller list, clock, timers, windows
# and application are all doubles. Nothing is installed or activated.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-home.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
# AddressSanitizer requires CC to match Rust nightly's LLVM runtime.
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
sed -e 's/dispatch_after_f/fake_after/g' -e 's/dispatch_time/fake_time/g' \
    -e 's/CACurrentMediaTime/fake_now/g' -e 's/getpid/fake_pid/g' \
    native/front_home.rs > "$work/home.rs"
{
    echo '#[path="native/metal_library.rs"] pub mod metal_library;'
    echo '#[path="native/profile.rs"] pub mod profile;'
    echo "#[path=\"$work/home.rs\"] mod front_home;"
    cat native/checks/front_home.rs
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/home.a"
sed -n '/^\/\/ Quit with the Home button /,/^\/\/ The controller applet.s prompt /p' "$host/front_mac.m" \
    | sed -e 's/GCController\.controllers/[Double controllers]/g' \
        -e 's/\[GCControllerHomeButtonSettingsManager new\]/[Double new]/g' \
        -e 's/\[NSAnimationContext runAnimationGroup/[Double runAnimationGroup/g' \
        -e 's/\[NSTimer scheduledTimer/[Double scheduledTimer/g' \
        -e 's/NSDistributedNotificationCenter\.defaultCenter/[Double defaultCenter]/g' \
        -e 's/NSNotificationCenter\.defaultCenter/[Double defaultCenter]/g' \
        -e 's/\[NSCursor setHiddenUntilMouseMoves/[Double setHiddenUntilMouseMoves/g' \
        -e 's/\[NSRunningApplication runningApplications/[Double runningApplications/g' \
        -e 's/NSRunningApplication.currentApplication/[Double currentApplication]/g' \
        -e 's/NSWorkspace.sharedWorkspace/[Double sharedWorkspace]/g' \
        -e 's/\[NSWorkspaceOpenConfiguration configuration\]/[Double configuration]/g' > "$work/reference.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/home.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function \
        -fobjc-arc -fblocks -I"$host" -I"$work" native/checks/front_home.m "$@" \
        -framework Cocoa -framework QuartzCore -Wl,-dead_strip -o "$work/$side"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" > "$work/$side.out"
done
test "$(grep -c '^round ' "$work/reference.out")" = 256
grep -q '^post org.nxnative.paused.' "$work/reference.out"
grep -q '^post org.nxnative.resumed.' "$work/reference.out"
grep -q '^disconnect 1' "$work/reference.out"
grep -q '^fill ' "$work/reference.out"
grep -q '^terminate' "$work/reference.out"
cmp "$work/reference.out" "$work/rust.out"
env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/rust" invalid > "$work/invalid.out"
grep -q '^invalid UTF-8 handled' "$work/invalid.out"
grep -q '^disconnect timer retired' "$work/invalid.out"
echo 'Home, launcher and disconnect matched 256 synthetic sessions with mock windows, timers and controllers'
