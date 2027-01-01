#!/bin/sh
# The pinned Objective-C prompt and Rust implementation run in separate
# processes. Both use the same Rust driver and Foundation-only mock views.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-prompt.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
# ASan needs a Clang matching the Rust nightly LLVM runtime.
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
sed '/^#import /d' engine/dm/host/home_quit_mac.h > "$work/prompt.inc"
for side in reference rust; do
    set --
    if [ -n "$san" ]; then set -- +nightly -Zsanitizer=address; fi
    define=
    if [ "$side" = reference ]; then set -- "$@" --cfg reference; define=-DREFERENCE; fi
    rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O --crate-type=staticlib \
        -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_prompt.rs -o "$work/check.a"
    "$cc" -mcpu="$cpu" -O2 $san $define -Wall -Wextra -Werror -Wno-unused-function \
        -fobjc-arc -fblocks -I"$work" native/checks/front_prompt.m "$work/check.a" \
        -framework Foundation -framework CoreGraphics -Wl,-dead_strip -o "$work/$side"
    if otool -L "$work/$side" | grep -E '/(AppKit|QuartzCore)\.framework/'; then
        echo 'Unexpected live graphics or AppKit dependency' >&2; exit 1
    fi
    if nm -u "$work/$side" | grep -E '(^|[[:space:]])_(CG(Display|MainDisplay|Window|Event|Screen|Context)|NSApp$)'; then
        echo 'Unexpected display or input dependency' >&2; exit 1
    fi
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
test "$(grep -c '^trial ' "$work/rust.out")" -eq 320
test "$(grep -c '^shape ' "$work/rust.out")" -eq 640
test "$(grep -c '^fill ' "$work/rust.out")" -eq 1280
grep -q '^row 0 hits 0$' "$work/rust.out"
grep -Eq '^row 1 hits [1-9]' "$work/rust.out"
echo 'Home and controller prompts matched 320 synthetic card, menu, click, ring, label and glyph sessions'
