#!/bin/sh
# Compare startup keyboard preference selection, including its diagnostics.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-keymap.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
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
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 \
    native/checks/front_keymap.rs -o "$work/keymap.a"

for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/keymap.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc \
        -I"$host" native/checks/front_keymap.m "$@" -framework Foundation \
        -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    nm -u "$work/$side" > "$work/$side.imports"
    if grep -q '_CFPreferences' "$work/$side.imports"; then
        echo 'Unexpected preferences import' >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" \
        CFFIXED_USER_HOME="$PWD" TMPDIR="$PWD" "$work/$side") > "$work/$side.out" 2>&1 \
        || { tail -20 "$work/$side.out" >&2; exit 1; }
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Mac keyboard preferences matched 768 synthetic saved maps and launch overrides'
