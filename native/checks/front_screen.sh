#!/bin/sh
# Only Foundation is linked. Both implementations see identical synthetic
# screen lists, window frames and backing-scale changes.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-screen.XXXXXXXX")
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
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_screen.rs -o "$work/screen.a"
sed -n '/^        const char [*]screen_env = getenv("DM_SCREEN");$/,/^        \[win makeKeyAndOrderFront:nil\];$/ {
    /makeKeyAndOrderFront/!p
}' "$host/front_mac.m" > "$work/screen.inc"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/screen.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -I"$work" -iquote "$host" \
        native/checks/front_screen.m "$@" -framework Foundation -Wl,-dead_strip -o "$work/$side"
    if otool -L "$work/$side" | grep -q 'AppKit.framework'; then
        echo 'Unexpected live AppKit dependency in screen check' >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    env -i PATH=/usr/bin:/bin HOME="$work/$side-home" TMPDIR="$work" "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Startup display placement matched 512 synthetic sessions across IDs, indices, localized names and mixed scales'
