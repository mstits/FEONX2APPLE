#!/bin/sh
# Compare startup policy and the exact sequence of focus-side effects.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front.XXXXXXXX")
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

# Only substitute the operating system endpoints. The boot path ends at the
# call to the AppKit bootstrap. The hold block keeps its state between events.
sed -e 's/c"NSProcessInfo"/c"TestProcessInfo"/g' -e 's/task_policy_set(/test_policy_set(/g' \
    native/front.rs > "$work/front.rs"
{
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo "#[allow(dead_code)] #[path=\"$work/front.rs\"] mod front;"
    cat native/checks/front.rs
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/front.a"
sed -n '/^void front_run(/,/^    @autoreleasepool {/{
    /static id<NSObject> game_activity;/d
    s/^    @autoreleasepool {/    feo_front_window(guest); }/
    p
}' "$host/front_mac.m" > "$work/entry.inc"
sed -n '/^        __block int hold =/,/^        };/{
    s/__block int hold/static int hold/
    p
}' "$host/front_mac.m" > "$work/hold.inc"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/front.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" -iquote "$host" native/checks/front.m "$@" \
        -framework Foundation -Wl,-dead_strip -o "$work/$side"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac frontend matched 384 startup policies and 12,288 synthetic focus transitions'
