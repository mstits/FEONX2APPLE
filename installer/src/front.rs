use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const FRONT: &str = "bbc4b89ca06157854a6a40b1ca9deb46c78f76c4d47c731d9d1aab475a43f2c7";
const SETTINGS: &str = "a12e6d59ef27868772dd5f5e01c1c8ef9756b688828d74603c060aeb2003c721";

// Rust owns startup, notification handlers and live menus. Keep the AppKit
// run loop in Objective-C, along with the pinned panel and picker.
pub fn apply(tree: &Path) -> Result<()> {
    let host = tree.join("dm/host");
    let path = host.join("front_mac.m");
    let settings = host.join("front_mac_live_settings_mac.inc");
    let src = pinned(&path, FRONT)?;
    let live = pinned(&settings, SETTINGS)?;
    // Keep the unrelated picker exactly as shipped. The menu, frame counter
    // and HUD logic on either side of it are provided by the Rust host.
    let picker = live
        .find("static NSString *dm_mac_amiibo_dir(")
        .context("Mac picker")?;
    let end = live[picker..]
        .find("static void dm_mac_menu_finalize(")
        .context("Mac menu setup")?;
    let src = render(&src)?;
    fs::write(settings, &live[picker..picker + end])?;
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
    // Retain the existing optional menus as a single block. Rust installs
    // them between Quit and Window just as in the original setup.
    splice(
        &mut src,
        "static void mac_power_observe(",
        "        // Cheats (hle_cheats.c): the rows rebuild",
        APPKIT,
    )?;
    splice(
        &mut src,
        "        [[bar addItemWithTitle:@\"Window\"",
        "#include \"front_mac_live_settings_mac.inc\"",
        "}\n\n",
    )?;
    splice(
        &mut src,
        "static void dm_mac_hdr_save_choice(",
        "static NSString *dm_mac_amiibo_dir(void);",
        "extern void dm_mac_hud_env_init(void);\n",
    )?;

    for (from, to) in [
        ("#import \"front_hdr_apple.h\"", ""),
        ("#include \"front_role.h\"", "#include <mach/task_policy.h>"),
        ("#import \"front_text_apple.h\"", ""),
        ("#import \"front_mac_prefs.h\"", ""),
        ("#include \"user_select_mac.h\"", ""),
        (
            "#include \"err_dialog_mac.h\"",
            "#include \"modal_alert_mac.h\"",
        ),
        ("#import \"front_mac_settings.h\"", ""),
        (" static void dm_mac_menu_finalize(NSMenu *bar);", ""),
        ("#include \"front_mac_input.h\"", ""),
        ("#include \"input_preferences_mac.h\"", ""),
    ] {
        anyhow::ensure!(src.contains(from), "Missing Mac front end binding {from}");
        src = src.replace(from, to);
    }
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

// These header-only AppKit factories return borrowed objects under ARC.
NSView *feo_hq_card_view(NSRect r, NSString *title, NSString *note, NSString *yes, NSString *no,
                         NSString *a, NSString *b, int on) {
    return hq_card_view(r, title, note, yes, no, a, b, on);
}
NSView *feo_hq_menu_view_click(NSRect r, NSString *title, NSArray *labels, NSInteger sel,
                              NSString *symbol, void (^row)(NSInteger)) {
    return hq_menu_view_click(r, title, labels, sel, symbol, row);
}
NSView *feo_hq_hold_view(NSRect r, NSString *label, CAShapeLayer **ring) {
    return hq_hold_view(r, label, ring);
}
void feo_hq_hold_set(CAShapeLayer *ring, double fill) { hq_hold_set(ring, fill); }
NSTextField *feo_hq_label(NSString *text, CGFloat size, NSFontWeight weight, NSColor *color, int wrap) {
    return hq_label(text, size, weight, color, wrap);
}
NSImageView *feo_hq_glyph(NSString *symbol, NSString *fallback, CGFloat size, NSColor *color) {
    return hq_glyph(symbol, fallback, size, color);
}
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
