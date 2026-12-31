#!/bin/sh
# No live AppKit session, IOHID, or controllers. A Foundation run loop
# accepts synthetic controller applets from a separate guest queue.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-input.XXXXXXXX")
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
{
    cat native/checks/front_input.rs
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/mapping.rs"] mod mapping;'
    echo '#[path="native/front_input.rs"] mod front_input;'
    echo 'mod kbd_mac { type Object = *const std::ffi::c_void; type Text = *const std::ffi::c_char;'
    echo '#[repr(C)]'
    sed -n '/^pub(crate) struct Front {/,/^}/p' native/kbd_mac.rs
    echo '}'
} > "$work/fixture"
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O --crate-type=staticlib \
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/input.a" < "$work/fixture"
# Keep the upstream callback layout, policy, keyboard monitor, and prompt
# implementation intact. Only the surrounding UI / hardware is replaced.
sed -n '/^typedef struct {$/,/^} kbd_hid_front;/p' "$host/kbd_hid_mac.h" > "$work/keyboard.h"
{
    sed -n '54,57p;407,506p;917,1003p' "$host/front_mac.m"
    echo 'static NSEvent *key_event(NSEvent *e) { NSWindow *win = g_win;'
    sed -n '2595,2604p' "$host/front_mac.m"
    echo '}'
} > "$work/input.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/input.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/front_input.m "$@" \
        -framework Foundation -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/$side") \
        > "$work/$side.out" 2> "$work/$side.log"
    # Verify the explicit safety difference separately from the byte comparison.
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/$side" --malformed) \
        > "$work/$side.malformed" 2> "$work/$side.malformed.log" || {
            tail -25 "$work/$side.malformed.log" >&2
            exit 1
        }
done
cmp "$work/reference.out" "$work/rust.out"
cmp "$work/reference.log" "$work/rust.log"
echo 'Mac input matched 256 synthetic sessions with key routing, focus, modal holds and controller prompts'
