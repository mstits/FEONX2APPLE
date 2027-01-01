#!/bin/sh
# Exercise startup, manual transitions, refusal callbacks and cancellation
# against the pinned Mac front end. No AppKit window or real Space is used.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-fullscreen.XXXXXXXX")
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
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_fullscreen.rs -o "$work/fullscreen.a"
sed -n '/^        if (want_fs) {$/,/^        \/\/ The pointer hides /p' \
    "$host/front_mac.m" > "$work/fullscreen.inc"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/fullscreen.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" native/checks/front_fullscreen.m "$@" -framework Foundation \
        -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -E ' _(dispatch_async|CACurrentMediaTime|NSWindow|NSApp|NSWorkspace)'; then
        echo 'Unexpected live clock, dispatch or AppKit import' >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" \
        "$work/$side") > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
test "$(grep -c '^session ' "$work/rust.out")" = 512
test "$(grep -c '^handoff ' "$work/rust.out")" = 256
for marker in 'asking once more' '^opaque ' '^entry callback' '^exit callback' '^nested refusal'; do
    grep -q "$marker" "$work/rust.out" || { echo "Missing fullscreen coverage for $marker" >&2; exit 1; }
done
echo 'Mac fullscreen matched 512 synthetic launches and 256 handoffs including delayed activation, Space changes and retries'
