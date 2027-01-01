#!/bin/sh
# AppKit registration is recorded by Foundation-only doubles. Both sides
# drive the copied event monitor through the real keyboard implementation.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-devices.XXXXXXXX")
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
export FEO_MSL_TABLE="$work/table.rs" TEST_KBD_FRONT="$work/keyboard.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
{
    echo '#[repr(C)]'
    sed -n '/^pub(crate) struct Front {/,/^}/p' native/kbd_mac.rs
} > "$TEST_KBD_FRONT"
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O --crate-type=staticlib \
    -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/front_devices.rs -o "$work/devices.a"

# Reuse the front_input window and transport doubles, without its trial driver.
sed '/^static void key(/,$d' native/checks/front_input.m > "$work/input_fixture.h"
sed -n '/^typedef struct {$/,/^} kbd_hid_front;/p' "$host/kbd_hid_mac.h" > "$work/keyboard.h"
sed -n '54,57p;407,506p;917,1003p' "$host/front_mac.m" > "$work/input.h"
sed -n '/^        dm_haptics_apple_init();$/,/^        \/\/ Lifecycle /p' "$host/front_mac.m" |
    sed 's/\[NSEvent addLocalMonitor/[TestMonitor addLocalMonitor/' > "$work/setup.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/devices.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/front_devices.m "$@" \
        -framework Foundation -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -E ' _(IOHID|GCController|CFPreferences|OBJC_CLASS_\$_NS(Window|Application|Event|Cursor))'; then
        echo "Unexpected hardware, preferences or AppKit import in $side" >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/$side") \
        > "$work/$side.out" 2> "$work/$side.log" || {
            tail -25 "$work/$side.log" >&2
            exit 1
        }
    test "$(grep -c '^session ' "$work/$side.out")" = 256
    test "$(grep -c '^monitor ' "$work/$side.out")" = 256
    test "$(grep -c '^event ' "$work/$side.out")" = $((256 * 12))
    grep -q '^exit handlers ran$' "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
cmp "$work/reference.log" "$work/rust.log"
echo 'Mac input setup matched 256 synthetic sessions with controller observers, keyboard monitors and close callbacks'
