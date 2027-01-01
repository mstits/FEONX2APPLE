#!/bin/sh
# Pin both notification sections, including their delayed startup checks.
# Only Foundation is linked. Windows, screens and the main queue are doubles.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-lifecycle.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
# When using ASan, set CC to the Clang matching nightly's LLVM.
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O --crate-type=staticlib \
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_lifecycle.rs -o "$work/lifecycle.a"
sed -n '/^        \/\/ Covered, /,/^        \/\/ Main menu:/p
        /^        \/\/ Lifecycle (hle.h /,/^        \/\/ Guest thread:/p' \
    "$host/front_mac.m" > "$work/observers.inc"
test "$(grep -c 'addObserverForName:' "$work/observers.inc")" -eq 11
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/lifecycle.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" native/checks/front_lifecycle.m "$@" -framework Foundation \
        -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -E ' _(OBJC_CLASS_\$_(NSWindow|NSCursor|NSApplication|NSScreen)|dispatch_(after|time))'; then
        echo 'Unexpected AppKit or live scheduling import' >&2; exit 1
    fi
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
test "$(grep -c '^trial ' "$work/rust.out")" -eq 512
for marker in 'window visible' 'window covered' 'nested screen' 'nested visibility' \
              'level 0' 'level 3' 'focus 2' 'focus 3' 'sync panel' 'startup lifetime checked'; do
    grep -q "$marker" "$work/rust.out" || { echo "Missing lifecycle coverage for $marker" >&2; exit 1; }
done
echo 'Window lifecycle and visibility matched 512 simulated focus, fullscreen, minimize and display sessions'
