#!/bin/sh
# Draw only generated pixels, using Foundation, ImageIO and a simulated AppKit
# hierarchy. No window, browser, Metal device or real album is involved.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-shot.XXXXXXXX")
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

# Run real save logic against a fixed clock and a controllable scheduler.
sed -e 's/NSLayoutConstraint/TestLayoutConstraint/g' -e 's/c"NSDate"/c"TestDate"/g' -e 's/c"NSThread"/c"TestThread"/g' \
    -e 's/NSHomeDirectory/test_home/g' -e 's/dispatch_async_f/test_async_f/g' \
    -e 's/dispatch_after_f/test_after_f/g' -e 's/dispatch_time/test_time/g' \
    -e 's/CFURLCreateFromFileSystemRepresentation/test_file_url/g' \
    -e 's/CGImageDestinationCreateWithURL/test_destination/g' \
    -e 's/CGImageDestinationFinalize/test_finalize/g' -e 's/ link(/ test_link(/g' \
    native/front_shot.rs > "$work/front_shot.rs"
{
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    cat native/checks/front_shot.rs
    echo "#[path=\"$work/front_shot.rs\"] mod front_shot;"
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/shot.a"

sed -n '/^static CGFloat hq_scale(/p' "$host/home_quit_mac.h" > "$work/reference.h"
sed -n -e '/^@interface DmShotOverlay /,/^static DmShotTarget \*g_shot_target;/p' \
    -e '/^static NSView \*g_prog;/,/^void front_web_detach(/p' \
    "$host/front_mac.m" >> "$work/reference.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/shot.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/front_shot.m "$@" \
        -framework Foundation -framework CoreGraphics -framework ImageIO \
        -framework UniformTypeIdentifiers -Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" TZ=UTC "$work/$side") \
        > "$work/$side.out" 2> "$work/$side.log" || { tail -25 "$work/$side.log" >&2; exit 1; }
done
cmp "$work/reference.out" "$work/rust.out"
diff -r "$work/reference-home" "$work/rust-home"
echo 'Mac screenshots, progress and offline views matched 384 synthetic sessions, including PNG bytes, collision handling and stale callbacks'
