use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const FRONT: &str = "bbc4b89ca06157854a6a40b1ca9deb46c78f76c4d47c731d9d1aab475a43f2c7";
const SETTINGS: &str = "a12e6d59ef27868772dd5f5e01c1c8ef9756b688828d74603c060aeb2003c721";

// Keep window construction, notification registration and the remaining
// menu UI in the pinned tree. Rust owns the live settings and overlays.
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
    splice(
        &mut src,
        "void front_run(",
        "    @autoreleasepool {",
        "void feo_front_window(void (*guest)(void)) {\n",
    )?;
    splice(
        &mut src,
        "        __block int hold =",
        "        v.wantsLayer = YES;",
        "",
    )?;
    splice(
        &mut src,
        "        {   // HDR (DmHdrMenu",
        "        NSMenu *controls =",
        "        install_hdr_menu(wm);\n",
    )?;
    splice(
        &mut src,
        "            if (e.window != win)",
        "        }];",
        "            return key_event(e);\n",
    )?;
    splice(
        &mut src,
        "// Progress screen of the prepare step",
        "#include \"front_mac_live_settings_mac.inc\"",
        "",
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
        (
            "static void dm_mac_hdr_save_choice(int mode); static void dm_mac_hud_env_init(void); static void dm_mac_hud_init(CAMetalLayer *layer); static void dm_mac_fps_init(void); ",
            "extern void dm_mac_hud_env_init(void), dm_mac_hud_init(CAMetalLayer *), dm_mac_fps_init(void);\n",
        ),
        (
            "static void dm_mac_menu_finalize(NSMenu *bar);",
            "extern void dm_mac_menu_finalize(NSMenu *bar);",
        ),
        (
            "static void mac_power_observe(void)",
            "void feo_front_power_observe(void)",
        ),
        (
            "[NSApplication sharedApplication];",
            "[NSApplication sharedApplication]; register_view_classes();",
        ),
        (
            "static DmAppDelegate *app_delegate; app_delegate = [DmAppDelegate new];",
            "static id<NSApplicationDelegate> app_delegate; app_delegate = [NSClassFromString(@\"DmAppDelegate\") new];",
        ),
        (
            "static DmWinDelegate *wd; wd = [DmWinDelegate new];",
            "static id<NSWindowDelegate> wd; wd = [NSClassFromString(@\"DmWinDelegate\") new];",
        ),
        (
            "[[DmGameView alloc]",
            "[[NSClassFromString(@\"DmGameView\") alloc]",
        ),
        ("v.syncKeepOnTop =", "g_sync_top ="),
        (
            "g_layer = [CAMetalLayer layer];",
            "g_layer = [CAMetalLayer layer]; feo_front_set_layer(g_layer);",
        ),
        ("g_win = win;", "g_win = win; feo_front_set_window(win);"),
        (
            "g_shot_target = [DmShotTarget new];",
            "static id g_shot_target; g_shot_target = shot_target();",
        ),
        (
            "g_fs_asked = CACurrentMediaTime(); g_fs_starting = 1;",
            "start_fullscreen();",
        ),
        (
            "key_map_default(&g_keys); key_state_clear(&g_key_state);",
            "",
        ),
        (
            "if (keys) key_map_parse(&g_keys, keys.UTF8String);",
            "init_bindings(keys.UTF8String);",
        ),
        ("front_mac_input_init(&g_in, ", "init_input("),
        ("g_has_window", "G_HAS_WINDOW"),
        ("g_fullscreen", "G_FULLSCREEN"),
        ("g_fs_starting", "G_FS_STARTING"),
        ("g_fs_entering", "G_FS_ENTERING"),
        ("g_fs_exiting", "G_FS_EXITING"),
        ("g_window_covered", "G_WINDOW_COVERED"),
        ("g_focus_keep", "G_FOCUS_KEEP"),
        ("g_text_box", "feo_front_modal()"),
        ("g_bg", "bg_active()"),
        ("g_dc.paused", "dc_paused()"),
        ("sync_hold(", "feo_sync_window_hold("),
    ] {
        anyhow::ensure!(src.contains(from), "Missing Mac front end binding {from}");
        src = src.replace(from, to);
    }
    Ok(src)
}

const BRIDGE: &str = r#"
_Static_assert(sizeof(BOOL) == 1 && sizeof(NSRect) == 32 && sizeof(NSSize) == 16, "AppKit ABI");
_Static_assert(DM_CLOCK_MAC_FOCUS == 6 && TASK_CATEGORY_POLICY == 1 &&
               TASK_CATEGORY_POLICY_COUNT == 1 && TASK_DEFAULT_APPLICATION == 7, "Host activity policy");
_Static_assert((NSActivityUserInitiated | NSActivityLatencyCritical) == 0xff00ffffffULL,
               "Game activity options");
static CAMetalLayer *g_layer;
static NSWindow *g_win;
typedef struct { void (*fn)(void); } guest_arg;
extern void *guest_tramp(void *);
extern void feo_front_set_window(NSWindow *), feo_front_set_layer(CAMetalLayer *);
extern void register_view_classes(void), install_hdr_menu(NSMenu *);
extern void front_hdr_layer_apply(CAMetalLayer *, int);
extern id shot_target(void);
extern void screen_refresh(NSScreen *), layer_opaque_sync(NSScreen *, int);
extern int win_fullscreen(NSWindow *);
extern void screen_match_apply(void), start_fullscreen(void);
extern _Atomic int G_FULLSCREEN, G_HAS_WINDOW, G_FS_ENTERING, G_FS_EXITING;
extern _Atomic int G_FS_STARTING, G_WINDOW_COVERED;
extern int G_FOCUS_KEEP, feo_front_modal(void);
extern void init_input(int, int, int), init_bindings(const char *);
extern void input_sync(int, int, int), focus_sync(void), display_awake(int);
extern void kbd_player_start(void), dc_count_changed(int);
extern void hq_start(void), hq_close(void), hq_log_setting(void), bg_start(void);
extern bool bg_active(void), dc_paused(void);
extern NSEvent *key_event(NSEvent *);
extern void feo_sync_window_hold(BOOL, BOOL, BOOL);
@interface DmGameView : NSView
@property(nonatomic) BOOL pauseOnFocusLoss;
@property(nonatomic) BOOL keepOnTop;
- (void)fitDrawable;
- (void)togglePauseOnFocusLoss:(id)sender;
- (void)toggleKeepOnTop:(id)sender;
- (void)toggleMuteSound:(id)sender;
- (void)toggleStickMotion:(id)sender;
- (void)reassignPlayers:(id)sender;
@end
static void (^g_sync_top)(BOOL);
static void (^g_fs_failed)(void), (^g_fs_exit_failed)(void), (^g_fs_cancel)(void);
void sync_keep_on_top(bool on) { if (g_sync_top) g_sync_top(on); }
void fs_failed(void) { void (^cb)(void) = g_fs_failed; if (cb) cb(); }
void fs_exit_failed(void) { void (^cb)(void) = g_fs_exit_failed; if (cb) cb(); }
void fs_cancel(void) { void (^cb)(void) = g_fs_cancel; g_fs_cancel = nil; if (cb) cb(); }
void set_fs_failed(void (*cb)(void)) { if (cb) g_fs_failed = ^{ cb(); }; else g_fs_failed = nil; }
void set_fs_exit_failed(void (*cb)(void)) { if (cb) g_fs_exit_failed = ^{ cb(); }; else g_fs_exit_failed = nil; }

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
