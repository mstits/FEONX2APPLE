#!/bin/sh
# Foundation-only AppKit doubles and an in-memory CFPreferences replacement.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-panel.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-11.0}
case ${FEO_SANITIZER:-} in
    ""|address) ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
# Keep the pinned map, panel and startup through the legacy plist load.
# Expose the registry to the Rust test, leaving hardware routines as declarations.
# Use the SDK for AppKit types, but resolve UI classes at runtime so the pin
# dispatches to the same Foundation-based doubles as the Rust host.
{
    sed -nE 's/^static inline void (dm_mac_l10n_apply(_view|_window|_alert)?\(.*\)) \{$/void \1;/p' "$host/mac_menu_l10n.h"
    sed -nE '
        /^enum \{ PAD_OFF,/p
        /^@interface DMController : NSObject/,/^@end/ {
            /^@interface |^@public|^    int slot,|^    BOOL feature_warning,|^    int pad_mode|^\}|^@property NSString |^@end/p
        }
        /^@implementation DMController$/,/^@end/ { /^@/p; }
        /^static NSMutableArray<DMController \*> \*g_devices;/s/^static //p
        /^static int g_merge,/s/^static (int g_merge),.*/\1;/p
        /^static void (steam_keepalive|controller_reset_motion|controller_attach_motion)\(.*;$/s/^static //p
        /^static void controller_publish\(/s/^static (.*) \{$/\1;/p
        /^static NSMutableDictionary \*g_maps;/,/^static BOOL g_map_fixed/ {
            s/^static pad_map /pad_map /
            p
        }
        /^static NSString \*controller_map_key/,/^static BOOL controller_import_map/ {
            s/^static void controller_load_map/void controller_load_map/
            p
        }
        /^    if\(g_map_fixed\) return NO;/,/^\}/p
        /^static NSArray<NSString \*> \*source_names/,/^NSMenu \*front_controllers_menu/ {
            s/^static void controller_panel_refresh/void controller_panel_refresh/
            p
        }
        /^    if \(!g_panel\) g_panel=/,/^\}/p
        /^void front_controllers_start\(/,/^    g_legacy_maps=/ {
            /^    g_legacy_maps=/s/$/ }/
            p
        }
    ' "$host/controllers_mac.m"
} | sed -E 's/\[(NSPanel|NSButton|NSPopUpButton|NSView|NSTextField|NSScrollView|NSAlert|NSMenu) /[NSClassFromString(@"\1") /g' > "$work/reference.m"
run() {
    side=$1
    shift
    rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
        -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 -Clink-arg=-Wl,-dead_strip \
        -lframework=Foundation -lframework=CoreFoundation native/checks/pad_panel.rs -o "$work/$side"
    if otool -L "$work/$side" | grep -Eq '(AppKit|GameController)\.framework'; then
        echo "Unexpected UI or controller dependency" >&2
        exit 1
    fi
    if nm -u "$work/$side" | grep -q '_CFPreferences'; then
        echo "Unexpected preferences import" >&2
        exit 1
    fi
    mkdir -p "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" DM_ROOT="$PWD" "$work/$side") \
        > "$work/$side.out" 2> "$work/$side.log" || { tail -20 "$work/$side.log" >&2; exit 1; }
    test "$(grep -c '^round ' "$work/$side.out")" -eq 256
    test "$(grep -c '^step ' "$work/$side.out")" -eq 1025
}
check() {
    san=$1
    shift
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fno-autolink -fno-modules \
        -DDM_GAME_PROFILE_IMPL -I"$host" -include AppKit/AppKit.h -include pad_map.h \
        -include input_preferences_mac.h -c "$work/reference.m" -o "$work/reference.o"
    run reference "$@" --cfg reference -Clink-arg="$work/reference.o"
    run rust "$@"
    cmp "$work/reference.out" "$work/rust.out"
    cmp "$work/reference.log" "$work/rust.log"
}
if [ "${FEO_SANITIZER:-}" = address ]; then
    # Apple Clang and rustc ship incompatible ASan runtimes. Instrument
    # each language separately and compare the complete traces both times.
    runtime=$("$cc" --print-resource-dir)/lib/darwin
    check -fsanitize=address -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime"
    check "" +nightly -Zsanitizer=address
else
    check ""
fi
echo 'Controller mapping panel matched 256 synthetic sessions with mock AppKit, preferences and registry'
