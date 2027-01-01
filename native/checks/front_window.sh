#!/bin/sh
# Window and Metal setup with Foundation doubles. No real run loop, GPU
# device or guest thread. The fixture drains the fake queue after setup.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-window.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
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
sed -e 's/pthread_create(/test_thread(/g' -e 's/dispatch_async_f(/test_dispatch(/g' \
    native/front_window.rs > "$work/window.rs"
{
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/present.rs"] mod present;'
    echo "#[path=\"$work/window.rs\"] mod front_window;"
    cat native/checks/front_window.rs
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/window.a"

# Keep the pinned startup order. Replace only the separately compared
# components (the screen picker, menus and event handlers) with recorders.
{
    sed -n '/^        \[NSApp setActivationPolicy:/,/^        __block int hold =/ { /__block int hold =/!p; }' "$host/front_mac.m"
    sed -n '/^        v.wantsLayer = YES;/,/^        \[win center\];/p' "$host/front_mac.m"
    sed -n '/^        const char [*]screen_env = getenv("DM_SCREEN");/s/.*/        place(win, v);/p' "$host/front_mac.m"
    sed -n '/^        \[win makeKeyAndOrderFront:nil\];/,/^        \/\/ Covered,/ { /\/\/ Covered,/!p; }' "$host/front_mac.m"
    sed -n '
        /^        \/\/ Covered, /s/.*/        occlusion(win);/p
        /^        NSApp.mainMenu = bar;/s/.*/        test_menu(NSApp, v, win.title, want_top, strict_focus_keep);/p
        /^        if (want_fs) {/s/.*/        if (want_fs) startup(win);/p
        /^        if (idle > 0) {/s/.*/        test_cursor(win, idle, start_hidden);/p
        /^        dm_haptics_apple_init();/s/.*/        test_devices(win);/p
        /^        \/\/ Lifecycle (hle.h /s/.*/        lifecycle(win, v);/p
    ' "$host/front_mac.m"
    sed -n '/^        static guest_arg ga;/,/^        pthread_t th;/p' "$host/front_mac.m"
    echo '        pthread_attr_destroy(&a);'
} > "$work/reference.inc"
# The production front end now runs entirely in Rust. Keep the original
# window, prompt and picker ABI assertions against the installed SDK.
{
    sed -n '/^enum .*DM_CLOCK_MAC_FOCUS/p' "$host/dm.h"
    cat <<'ABI'
#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>
#include <sys/stat.h>
#include <mach/task_policy.h>
#include <pthread.h>
_Static_assert(sizeof(BOOL) == 1 && sizeof(NSRect) == 32 && sizeof(NSSize) == 16, "AppKit ABI");
_Static_assert(DM_CLOCK_MAC_FOCUS == 6 && TASK_CATEGORY_POLICY == 1 &&
               TASK_CATEGORY_POLICY_COUNT == 1 && TASK_DEFAULT_APPLICATION == 7, "Host activity policy");
_Static_assert((NSActivityUserInitiated | NSActivityLatencyCritical) == 0xff00ffffffULL,
               "Game activity options");
_Static_assert((NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                NSWindowStyleMaskResizable) == 11 && NSBackingStoreBuffered == 2,
               "Mac window creation");
_Static_assert(NSWindowCollectionBehaviorFullScreenPrimary == 128 &&
               (NSWindowCollectionBehaviorCanJoinAllSpaces |
                NSWindowCollectionBehaviorFullScreenAuxiliary) == 257 &&
               NSWindowStyleMaskFullScreen == (1 << 14) && NSWindowOcclusionStateVisible == 2 &&
               NSFloatingWindowLevel == 3 && NSNormalWindowLevel == 0 &&
               NSApplicationActivationPolicyRegular == 0, "Mac window policy");
_Static_assert(sizeof(pthread_attr_t) <= 64 && _Alignof(pthread_attr_t) <= 8, "Mac thread attributes");
_Static_assert(sizeof(struct stat) == 144 && offsetof(struct stat, st_mode) == 4 &&
               offsetof(struct stat, st_size) == 96, "Mac picker metadata");
_Static_assert(NSDirectoryEnumerationSkipsHiddenFiles == 4 && NSModalResponseOK == 1, "Mac picker policy");
_Static_assert(sizeof(CATransform3D) == 128 && sizeof(NSEdgeInsets) == 32, "Home prompt geometry");
_Static_assert((NSViewWidthSizable | NSViewHeightSizable) == 18 && NSTextAlignmentCenter == 1 &&
               NSUserInterfaceLayoutOrientationVertical == 1 && NSLayoutAttributeCenterX == 9 &&
               NSLineBreakByTruncatingTail == 4 && NSLayoutConstraintOrientationHorizontal == 0 &&
               NSLayoutPriorityDefaultLow == 250, "Home prompt layout");
ABI
} | "$cc" -Werror -fsyntax-only -x objective-c -
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/window.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$work" -iquote "$host" native/checks/front_window.m "$@" \
        -framework Foundation -Wl,-dead_strip -o "$work/$side"
    if otool -L "$work/$side" | grep -Eq '(AppKit|Metal)\.framework'; then
        echo 'Unexpected framework in isolated window test' >&2
        exit 1
    fi
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" > "$work/$side.out"
done
test "$(grep -c '^round ' "$work/reference.out")" = 768
cmp "$work/reference.out" "$work/rust.out"
# Malformed profile names cannot be passed to AppKit. Check the safe
# fallback separately, without asking the pinned code to raise an exception.
env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/rust" bad-title > "$work/fallback.out"
test "$(grep -c '^menu Game ' "$work/fallback.out")" = 2
echo 'Mac window setup matched 768 synthetic launches, delegate lifetimes and deferred activations'
