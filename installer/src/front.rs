use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const FRONT: &str = "bbc4b89ca06157854a6a40b1ca9deb46c78f76c4d47c731d9d1aab475a43f2c7";
const SETTINGS: &str = "a12e6d59ef27868772dd5f5e01c1c8ef9756b688828d74603c060aeb2003c721";
const PROMPT: &str = "a43a62f5d3569ca389ea0c52777140cd6b76859bb33bdbbd9f839e91474f6804";

// Rust owns startup, notification handlers and live menus. Keep the AppKit
// run loop in Objective-C, along with the pinned panel.
pub fn apply(tree: &Path) -> Result<()> {
    let host = tree.join("dm/host");
    let path = host.join("front_mac.m");
    let settings = host.join("front_mac_live_settings_mac.inc");
    let prompt = host.join("home_quit_mac.h");
    let src = pinned(&path, FRONT)?;
    pinned(&settings, SETTINGS)?;
    pinned(&prompt, PROMPT)?;
    let src = render(&src)?;
    fs::write(settings, "extern void feo_front_catalog(NSMenu *bar);\n")?;
    fs::write(prompt, PROMPT_API)?;
    fs::write(path, src)?;
    Ok(())
}

// The pin guards the entire file. Named boundaries make the surviving UI
// sections explicit and fail on a moved or renamed method during an update.
fn splice(src: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let a = src
        .find(start)
        .with_context(|| format!("Missing Mac front end section {start}"))?;
    let b = src[a..]
        .find(end)
        .with_context(|| format!("Missing Mac front end boundary {end}"))?;
    src.replace_range(a..a + b, body);
    Ok(())
}

fn render(source: &str) -> Result<String> {
    let mut src = source.to_owned();
    // Window, keyboard and display setup no longer need their C helpers.
    // Keep the original localization and modal facilities for the panel.
    splice(
        &mut src,
        "#import <ImageIO/ImageIO.h>",
        "#include \"dm.h\"",
        "",
    )?;
    splice(
        &mut src,
        "#include \"front_role.h\"",
        "#include \"front.h\"",
        "#include <mach/task_policy.h>\n#import \"mac_menu_l10n.h\"\n#include \"front_mac_live_settings_mac.inc\"\nextern void dm_mac_hud_env_init(void);\n",
    )?;
    splice(
        &mut src,
        "#include \"controllers_mac.h\"",
        "#include <errno.h>",
        "#include \"home_quit_mac.h\"\n#include \"modal_alert_mac.h\"\n",
    )?;
    splice(
        &mut src,
        "static CAMetalLayer *g_layer;",
        "// Metal reads MTL_HUD_ENABLED",
        BRIDGE,
    )?;
    splice(
        &mut src,
        "// Screenshots: Window",
        "@implementation DmCheatsPanel",
        "",
    )?;
    splice(
        &mut src,
        "// The Amiibo menu (hle_sdk16.c)",
        "static DmCheatsMenuDelegate *g_cheats_menu;",
        "",
    )?;
    // Preserve the surrounding menu setup. Only the optional picker moves.
    splice(
        &mut src,
        "        if (dm_game_imports(\"_ZN2nn3nfp\")) {",
        "        if (getenv(\"DM_CHEATS_WINDOW\")",
        "        feo_front_catalog(bar);\n",
    )?;
    splice(
        &mut src,
        "static void mac_power_observe(",
        "        // Cheats (hle_cheats.c): the rows rebuild",
        APPKIT,
    )?;
    let end = src
        .find("        [[bar addItemWithTitle:@\"Window\"")
        .context("Mac window menu")?;
    src.truncate(end);
    src.push_str("}\n");
    Ok(src)
}

const BRIDGE: &str = r#"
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
static NSWindow *g_win;
extern void feo_front_set_window(NSWindow *);
void feo_front_publish_window(NSWindow *win) {
    g_win = win;
    feo_front_set_window(win);
}

_Static_assert(sizeof(struct stat) == 144 && offsetof(struct stat, st_mode) == 4 &&
               offsetof(struct stat, st_size) == 96, "Mac picker metadata");
_Static_assert(NSDirectoryEnumerationSkipsHiddenFiles == 4 && NSModalResponseOK == 1, "Mac picker policy");
"#;

// The Mac runtime has only one consumer of this header. The production
// implementations and the six original bridge entry points now live in Rust.
const PROMPT_API: &str = r#"#pragma once
#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>
_Static_assert(sizeof(CATransform3D) == 128 && sizeof(NSEdgeInsets) == 32, "Home prompt geometry");
_Static_assert((NSViewWidthSizable | NSViewHeightSizable) == 18 && NSTextAlignmentCenter == 1 &&
               NSUserInterfaceLayoutOrientationVertical == 1 && NSLayoutAttributeCenterX == 9 &&
               NSLineBreakByTruncatingTail == 4 && NSLayoutConstraintOrientationHorizontal == 0 &&
               NSLayoutPriorityDefaultLow == 250, "Home prompt layout");
NSView *feo_hq_card_view(NSRect, NSString *, NSString *, NSString *, NSString *, NSString *, NSString *, int);
NSView *feo_hq_menu_view_click(NSRect, NSString *, NSArray *, NSInteger, NSString *, void (^)(NSInteger));
NSView *feo_hq_hold_view(NSRect, NSString *, CAShapeLayer **);
void feo_hq_hold_set(CAShapeLayer *, double);
NSTextField *feo_hq_label(NSString *, CGFloat, NSFontWeight, NSColor *, int);
NSImageView *feo_hq_glyph(NSString *, NSString *, CGFloat, NSColor *);
"#;

// Keep Cocoa's autorelease pool, shared application and event loop together.
// Rust finishes the complete window setup before control enters -run.
const APPKIT: &str = r#"
extern void feo_front_setup(void (*guest)(void));
void feo_front_window(void (*guest)(void)) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        feo_front_setup(guest);
        [NSApp run];
    }
}
void feo_sync_panel_level(void) {
    if (g_cheats_panel) [g_cheats_panel syncWindowLevel];
}
void feo_front_extra_menus(NSMenu *bar) {
"#;
