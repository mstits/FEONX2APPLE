#!/bin/sh
# Compare the real pinned menu and panel with the Rust host, using the same
# Foundation-only UI doubles, synthetic entries, and isolated file tree.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-cheats.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-11.0}
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"

# Extract the menu registration and both implementations directly. Substitute
# mock class lookups for UI endpoints. The pinned three view subclasses inherit
# the test view methods at runtime, without linking a real window server.
{
    cat <<'EOF'
#import <AppKit/AppKit.h>
#import <sys/stat.h>
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define DM_GAME_PROGRAM_ID 0x1234567890ABCDEFULL
extern void dm_log(const char *, ...), feo_front_catalog(NSMenu *);
extern NSWindow *g_win;
extern NSInteger modal_alert_run(NSAlert *, NSWindow *);
extern NSString *fixture_home(void);
_Static_assert(NSItemReplacementDirectory == 99 && NSUserDomainMask == 1 &&
    NSFileManagerItemReplacementWithoutDeletingBackupItem == 2 && NSVolumeEnumerationSkipHiddenVolumes == 2, "File APIs");
_Static_assert(NSTextMovementReturn == 16 && NSTextMovementCancel == 23 && NSControlSizeSmall == 1 &&
    NSLayoutAttributeLeading == 5 && NSWindowStyleMaskUtilityWindow == 16 &&
    NSDragOperationCopy == 1 && NSAlertFirstButtonReturn == 1000, "Panel ABI");
EOF
    sed -n '/^int dm_cheats_found(/,/^const char \*dm_cheats_source(/p' "$host/dm.h"
    sed -nE 's/^static inline (.*dm_mac_l10n_(apply(_view|_window|_alert|_cheats_rows)?|translate_cheat_(title|tooltip))\(.*\)) \{$/\1;/p' "$host/mac_menu_l10n.h"
    sed -n '
        /^\/\/ ---------- Cheats: the menu /,/^\/\/ The Amiibo menu /p
        /^static DmCheatsMenuDelegate \*g_cheats_menu;/p
        /^@implementation DmCheatsPanel {/,/^@end/p
    ' "$host/front_mac.m"
    echo 'void feo_sync_panel_level(void) { [g_cheats_panel syncWindowLevel]; }'
    echo 'void feo_front_extra_menus(NSMenu *bar) {'
    sed -n '/^        g_cheats_menu = /,/^        \[\[bar addItemWithTitle:@"Cheats"/p' "$host/front_mac.m"
    echo '        feo_front_catalog(bar);'
    sed -n '/^        if (getenv("DM_CHEATS_WINDOW")/,+1p' "$host/front_mac.m"
    echo '}'
} | sed -E '
    s/: NSPanel @end/: NSObject @end/
    s/: NSView @end/: NSObject @end/
    s/DmCheatsDropView \*content/NSView *content/
    s/NSHomeDirectory\(\)/fixture_home()/g
    s/NSFileManager\.defaultManager/[NSClassFromString(@"FixtureManager") defaultManager]/g
    s/\[NSTimer /[NSClassFromString(@"FixtureTimer") /g
    s/\[NSLayoutConstraint /[NSClassFromString(@"FixtureConstraint") /g
    s/(NSColor|NSMenuItem|NSPasteboard|NSFont)\.([a-zA-Z]+)/[NSClassFromString(@"\1") \2]/g
    s/\[(DmCheatsNSPanel|DmCheatsDropView|DmCheatsDocView|NSWorkspace|NSMenuItem|NSButton|NSMenu|NSStackView|NSTextField|NSSearchField|NSScrollView|NSLayoutConstraint|NSFont|NSImage|NSAlert) /[NSClassFromString(@"\1") /g
' > "$work/reference.m"

run() {
    side=$1
    shift
    rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
        -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 -Clink-arg=-Wl,-dead_strip \
        -lframework=Foundation -lframework=CoreFoundation native/checks/front_cheats.rs -o "$work/$side"
    if otool -L "$work/$side" | grep -q 'AppKit.framework'; then
        echo "Unexpected live AppKit dependency" >&2
        exit 1
    fi
    mkdir -p "$work/$side-home"
    for launch in 0 1; do
        (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" \
            CFFIXED_USER_HOME="$PWD" DM_CHEATS_WINDOW="$launch" "$work/$side") \
            > "$work/$side.$launch.out" 2> "$work/$side.log" \
            || { tail -20 "$work/$side.log" >&2; exit 1; }
        test "$(grep -c '^round ' "$work/$side.$launch.out")" -eq 256
        test "$(grep -c '^files ' "$work/$side.$launch.out")" -eq 256
    done
}
check() {
    san=$1
    shift
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -fno-autolink -fno-modules -c "$work/reference.m" -o "$work/reference.o"
    run reference "$@" --cfg reference -Clink-arg="$work/reference.o"
    run rust "$@"
    for launch in 0 1; do cmp "$work/reference.$launch.out" "$work/rust.$launch.out"; done
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        runtime=$("$cc" --print-resource-dir)/lib/darwin
        check -fsanitize=address -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime"
        check "" +nightly -Zsanitizer=address
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
echo 'Mac Cheats menu, panel, editing, timers and isolated file imports matched 512 synthetic sessions'
