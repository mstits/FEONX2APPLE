#!/bin/sh
# Foundation-only AppKit doubles and an in-memory CFPreferences replacement.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-panel.XXXXXXXX")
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
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/mapping.rs"] mod mapping;'
    echo '#[path="native/profile.rs"] mod profile;'
    echo '#[path="native/pad_panel.rs"] mod pad_panel;'
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/panel.a"
# Use the pinned mapping and panel methods, excluding controller hardware.
sed -n '
    /^static NSMutableDictionary \*g_maps;/,/^static BOOL g_map_fixed/p
    /^static NSString \*controller_map_key/,/^static BOOL controller_import_map/{p;d;}
    /^    if(g_map_fixed) return NO;/,/^}/p
    /^static NSArray<NSString \*> \*source_names/,/^NSMenu \*front_controllers_menu/{p;d;}
    /^    if (!g_panel) g_panel=/,/^}/p
' "$host/controllers_mac.m" > "$work/reference.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/panel.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc \
        -I"$host" -I"$work" native/checks/pad_panel.m "$@" \
        -framework Foundation -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -q '_CFPreferences'; then
        echo "Unexpected preferences import" >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" DM_ROOT="$PWD" "$work/$side") \
        > "$work/$side.out" 2> "$work/$side.log" || { tail -20 "$work/$side.log" >&2; exit 1; }
done
cmp "$work/reference.out" "$work/rust.out"
cmp "$work/reference.log" "$work/rust.log"
echo 'Controller mapping panel matched 256 synthetic sessions with mock AppKit, preferences and registry'
