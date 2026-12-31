// No Cocoa, UI session or live preference access. The mock controls implement
// just the properties observed by the upstream localizer.
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include <assert.h>
#include <stdio.h>

@class NSMenu, NSMenuItem, NSView, NSButton;
enum { NSLineBreakByTruncatingTail = 4 };
@interface Control : NSObject
@property(copy) NSString *title, *toolTip, *messageText, *informativeText;
@property(copy) NSString *accessibilityDescription, *stringValue, *placeholderString;
@property BOOL isSeparatorItem;
@property(getter=isBordered) BOOL bordered;
@property(getter=isEditable) BOOL editable;
@property SEL action;
@property(strong) NSMenu *menu, *submenu;
@property(readonly) BOOL hasSubmenu;
@property(strong) NSView *contentView, *documentView;
@property(strong) Control *image;
@property(copy) NSArray<NSMenuItem *> *itemArray;
@property(copy) NSArray<NSView *> *subviews, *views;
@property(copy) NSArray<NSButton *> *buttons;
@property NSInteger maximumNumberOfLines, syncCount;
@property NSUInteger lineBreakMode;
@end
@implementation Control
- (instancetype)init {
    if ((self = [super init])) _subviews = @[];
    return self;
}
- (BOOL)hasSubmenu { return self.submenu != nil; }
@end
#define MOCK(name, base) @interface name : base @end @implementation name @end
MOCK(NSMenu, Control)
MOCK(NSMenuItem, Control)
MOCK(NSWindow, Control)
MOCK(NSView, Control)
MOCK(NSButton, NSView)
MOCK(NSTextField, NSView)
MOCK(NSStackView, NSView)
MOCK(NSScrollView, NSView)
@interface NSPopUpButton : NSButton
- (void)synchronizeTitleAndSelectedItem;
@end
@implementation NSPopUpButton
- (void)synchronizeTitleAndSelectedItem { self.syncCount++; }
@end
@interface NSAlert : Control
- (NSButton *)addButtonWithTitle:(NSString *)title;
@end
@implementation NSAlert
- (NSButton *)addButtonWithTitle:(NSString *)title {
    NSButton *b = [NSButton new];
    b.title = title;
    self.buttons = [(self.buttons ?: @[]) arrayByAddingObject:b];
    return b;
}
@end

#ifdef REFERENCE
#import "reference.h"
#else
extern NSString *dm_mac_menu_match_lang(NSArray *, const char *);
extern void dm_mac_menu_reset_cache(void);
extern uint64_t dm_mac_menu_generation(void);
extern NSString *dm_mac_menu_active_lang(void);
extern NSString *dm_mac_menu_str(const char *, NSString *);
extern int dm_mac_menu_valid_fmt(NSString *, const char *);
extern NSString *dm_mac_menu_fmt1(const char *, NSString *, NSString *);
extern NSString *dm_mac_l10n_translate_text(NSString *, int);
extern NSString *dm_mac_l10n_translate_cheat_title(NSString *);
extern NSString *dm_mac_l10n_translate_cheat_tooltip(NSString *);
extern void dm_mac_l10n_apply_hq_texts(const char *, char [8][256], const char *);
extern void dm_mac_l10n_apply(NSMenu *);
extern void dm_mac_l10n_apply_view(NSView *);
extern void dm_mac_l10n_apply_window(NSWindow *);
extern void dm_mac_l10n_apply_alert(NSAlert *);
extern void dm_mac_l10n_apply_cheats_rows(NSView *);
#endif

static void emit(NSString *value) {
    printf("%lu %s\n", (unsigned long)value.length, value ? value.UTF8String : "<nil>");
}

static void labels(void) {
    NSArray *labels = @[
#include "labels.inc"
        @"Off", @"Cheats", @"Left out of this build: 自 — bad",
        @"Cheats for build abc: another version of the game, its addresses do not fit this one",
        @"α: anchored cheats, not compiled for this build yet",
        @"Cheats for 2.3 (build xyz) (another version of the game)",
        @"Quit X", @"Quit ", @"Remove 🐿", @"Remove ", @"— Window —", @"File — Source",
        @"No cheats for 1.2 (build 3)", @"Copied (run it in the nxnative folder): echo",
        @"Is “new” for this version of the game?", @"Is “” for this version of the game?",
        @"Its name does not say which build it is for. It will be used as the cheats of build 9.",
        @"Replace me?", @"The current one is kept as A.bak (an older B.bak is replaced).",
        @"Value (i32, -1, 2)", @"Value ()", @"8.2 (build 6): 1 cheats, 2 on, 3 master",
        @"a: build 1: 2 cheats, -8 on", @"build 2: 3 cheats, 4 on ", @"build 2: 3 cheats, 4 on, a master",
        @"Player 2: ", @"Player 4:Alfa", @"Player 27: Z", @"Player 1:", @"Player +2:   Δ",
        @"Player -9: X", @"Value (, )", @"Cheats for build  (another version of the game)",
        @"Player q: invalid", @"Off (nxnative only) (apply once)", @"Name — master code (always on)"
    ];
    assert(labels.count > 115);
    for (int ctx = 0; ctx < 11; ctx++) {
        for (NSString *input in labels) emit(dm_mac_l10n_translate_text(input, ctx));
    }
}

static NSMenuItem *item(NSString *title, const char *action) {
    NSMenuItem *i = [NSMenuItem new];
    i.title = title;
    i.action = action ? sel_registerName(action) : NULL;
    return i;
}

static void walk(unsigned round) {
    NSMenu *menu = [NSMenu new], *hdr = [NSMenu new];
    menu.title = @"Controllers";
    hdr.title = @"HDR";
    NSMenuItem *parent = item(@"HDR", NULL), *skip = item(@"Window", NULL);
    parent.submenu = hdr;
    skip.isSeparatorItem = YES;
    hdr.itemArray = @[item(@"Off", NULL), item(@"Game's HDR", NULL)];
    NSMenuItem *row = item(@"User — master code (always on) (apply once)", "toggleCheat:");
    row.toolTip = @"User — master code (always on) (apply once)\nApplied once: it writes one pass, then turns itself off.\nNote\n";
    menu.itemArray = @[parent, skip, item(@"Button Mapping…", NULL), item(@"Remove Input", "removeAmiibo:"),
        item(@"Quit App", "terminate:"), item(@"File — Test", "importFound:"), row, item(@"Off", "toggleCheat:")];
    dm_mac_l10n_apply(menu);
    dm_mac_l10n_apply(menu);
    emit(menu.title);
    emit(hdr.title);
    for (NSMenuItem *it in [menu.itemArray arrayByAddingObjectsFromArray:hdr.itemArray]) {
        emit(it.title);
        emit(it.toolTip);
    }
    NSArray *stamp = objc_getAssociatedObject(menu.itemArray[3], sel_registerName("_dmMacL10nItemTitle"));
    assert(stamp.count == 2 && [stamp[0] unsignedLongLongValue] == dm_mac_menu_generation());
    emit(stamp[1]);

    NSWindow *win = [NSWindow new];
    win.title = round & 1 ? @"Controller Mapping" : @"Cheats";
    NSStackView *stack = [NSStackView new];
    win.contentView = stack;
    NSScrollView *scroll = [NSScrollView new];
    NSTextField *field = [NSTextField new], *editable = [NSTextField new];
    field.maximumNumberOfLines = 1;
    field.stringValue = @"D-pad left";
    field.toolTip = @"Value (float, 2…6)";
    editable.editable = YES;
    editable.stringValue = @"Controllers";
    editable.placeholderString = @"Search";
    NSButton *button = [NSButton new];
    button.title = @"Recenter gyro";
    button.image = [Control new];
    button.image.accessibilityDescription = @"Details";
    button.toolTip = @"Show what it writes now, and its note";
    NSPopUpButton *popup = [NSPopUpButton new];
    popup.menu = [NSMenu new];
    popup.menu.itemArray = @[item(@"D-pad left", NULL), item(@"Off", NULL),
        item([NSString stringWithFormat:@"Player %u: 🎮 %u", round % 8 + 1, round], NULL)];
    scroll.documentView = popup;
    if (round % 2) scroll.subviews = @[popup];
    stack.subviews = @[field, editable, button];
    stack.views = @[field, scroll, scroll];
    dm_mac_l10n_apply_window(win);
    dm_mac_l10n_apply_view(stack);
    assert(popup.syncCount == 2 && [editable.stringValue isEqualToString:@"Controllers"]);
    emit(win.title);
    emit(field.stringValue);
    emit(field.toolTip);
    emit(editable.placeholderString);
    emit(button.title);
    emit(button.toolTip);
    emit(button.image.accessibilityDescription);
    for (NSMenuItem *it in popup.menu.itemArray) emit(it.title);
    printf("line %lu\n", (unsigned long)field.lineBreakMode);

    NSStackView *rows = [NSStackView new];
    NSButton *check = [NSButton new], *apply = [NSButton new], *copy = [NSButton new];
    check.title = @"Apply";
    apply.title = @"Apply";
    check.action = apply.action = sel_registerName("cheatClicked:");
    apply.bordered = YES;
    check.toolTip = apply.toolTip = @"Cheat (nxnative only)\nSwitching it off puts the game's original code back.";
    copy.title = @"Copy Command";
    copy.action = sel_registerName("copyCompile:");
    NSTextField *label = [NSTextField new];
    label.stringValue = @"Title (nxnative only)";
    label.toolTip = @"Title (nxnative only)\nRun by nxnative itself: it keeps the highest value seen since it was turned on; other engines see an empty entry.";
    rows.subviews = @[check, apply, copy, label];
    dm_mac_l10n_apply_cheats_rows(rows);
    emit(check.title);
    emit(check.toolTip);
    emit(apply.title);
    emit(copy.title);
    emit(label.stringValue);
    emit(label.toolTip);
    emit(dm_mac_l10n_translate_cheat_title(row.title));
    emit(dm_mac_l10n_translate_cheat_tooltip(@"Controls\nResolved weakly for this build: check its effect."));

    NSAlert *alert = [NSAlert new];
    alert.messageText = @"Controller mapping could not be saved";
    alert.informativeText = @"The mapping works for this session. Check the app log and available disk space.";
    if (round & 1) {
        [alert addButtonWithTitle:@"Cancel"];
        [alert addButtonWithTitle:@"Replace"];
    }
    dm_mac_l10n_apply_alert(alert);
    emit(alert.messageText);
    emit(alert.informativeText);
    for (NSButton *b in alert.buttons) emit(b.title);

    // Invalidate the stamps and use the persisted HDR context after translation.
    dm_mac_menu_reset_cache();
    hdr.itemArray = @[item(@"Off", NULL)];
    dm_mac_l10n_apply(menu);
    emit(hdr.itemArray[0].title);
    emit(menu.itemArray[3].title);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    @autoreleasepool {
        setenv("DM_MAC_MENU_LANG", "sv", 1);
        // Cold parallel access, with a separate pool for every reader.
        dispatch_apply(256, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^(size_t i) {
            @autoreleasepool {
                NSString *fallback = [NSString stringWithFormat:@"empty%zu", i];
                assert([dm_mac_menu_str("blank", fallback) isEqualToString:@"nonblank"]);
                assert([dm_mac_menu_str("missing", fallback) isEqualToString:fallback]);
            }
        });
        assert([dm_mac_menu_str("fallback", @"missing") isEqualToString:@"from en"]);
        emit(dm_mac_menu_str("blank", @"missing"));
        emit(dm_mac_menu_str(NULL, nil));
        emit(dm_mac_menu_str("", @"seed"));
        dm_mac_l10n_apply(nil);
        dm_mac_l10n_apply_alert(nil);
        dm_mac_l10n_apply_window(nil);
        dm_mac_l10n_apply_view(nil);
        dm_mac_l10n_apply_cheats_rows(nil);
        emit(dm_mac_l10n_translate_text(nil, 1));
        NSArray *langs = @[@"de", @"en", @"es", @"fr", @"it", @"ja", @"ko", @"pt-br", @"sv", @"zh"];
        NSArray *tags = @[@"  zh_Hans-CN", @"yue-Hant", @"chinese", @"Portuguese", @"pt-PT",
            @"english", @"german", @"deutsch", @"Korean", @"Japanese", @"Italian", @"SWEDISH",
            @"Spanish", @"French", @"kok-IN", @"frr-DE", @"eng", @"\tFR_ca\n", @"ko-kr", @""];
        NSArray *formats = @[@"%@ %@", @"%1$@/%1$@", @"%2$@ %1$d", @"%@ %% %d", @"%d%", @"%s",
            @"%0$d", @"%1$d %d", @"%1$d %1$@", @"%1$", @"%10$d", @"%%", @"%@%d%d%d", @"",
            @"%2$d%1$@", @"%1$@ %@ %1$@", @"%1$d", @"%% %@ %%", @"%3$d %1$@ %2$d",
            @"%1$@%2$d%3$d", @"%9$d%8$d%7$d%6$d%5$d%4$d%3$d%2$d%1$d", @"%d%%"];
        for (NSString *fmt in formats) {
            for (NSString *spec in @[@"@", @"@@", @"@d", @"d@", @"@dd", @"@ddd", @"d", @"", @"ddddddddd", @"dddddddddd"]) {
                printf("%d", dm_mac_menu_valid_fmt(fmt, spec.UTF8String));
            }
        }
        printf("%d%d\n", dm_mac_menu_valid_fmt(nil, ""), dm_mac_menu_valid_fmt(@"ok", NULL));
        for (unsigned i = 0; i < 256; i++) @autoreleasepool {
            NSString *tag = tags[i % tags.count], *lang = langs[i % langs.count];
            emit(dm_mac_menu_match_lang((NSArray *)@[@1, @"xxx", tag, lang], NULL));
            emit(dm_mac_menu_match_lang(@[lang], tag.UTF8String));
            emit(dm_mac_menu_match_lang((NSArray *)@[@4, tag], "xxx"));
            setenv("DM_MAC_MENU_LANG", lang.UTF8String, 1);
            setenv("DM_MAC_MENU_L10N", i > 9 && i % 19 == 0 ? "missing.json" : argv[1], 1);
            unsetenv("DM_MAC_MENU_TEXT");
            if (i >= 10) switch (i % 7) {
                case 0: setenv("DM_MAC_MENU_TEXT", "{bad", 1); break;
                case 1: setenv("DM_MAC_MENU_TEXT", "[]", 1); break;
                case 2: setenv("DM_MAC_MENU_TEXT", "{\"controllers.menu\":42,\"controllers.dst.dleft\":\"  \",\"app.quit\":\"%s\"}", 1); break;
                case 3: setenv("DM_MAC_MENU_TEXT", "{\"amiibo.remove\":\"Remove [%@]\",\"controllers.playerDevice\":\"%2$@%% [%1$d]\"}", 1); break;
                case 4: setenv("DM_MAC_MENU_TEXT", "{\"app.quit\":\"%1$@ %1$@\",\"controllers.menu\":\"  模型 \",\"homeQuit.title\":\"%d\"}", 1); break;
                case 5: setenv("DM_MAC_MENU_TEXT", "{\"homeQuit.hold\":\"\",\"controllers.playerDevice\":\"%@ %d\",\"amiibo.ok\":null}", 1); break;
            }
            dm_mac_menu_reset_cache();
            printf("round %u gen %llu\n", i, dm_mac_menu_generation());
            emit(dm_mac_menu_active_lang());
            emit(dm_mac_menu_fmt1("app.quit", @"Quit %@", i % 2 ? @"test" : nil));
            if (i < 10) labels();
            walk(i);
            const char *lines[] = {NULL, "hold\r\n\r\n\nnote", "\n\n\n\n\n\n\n", "a\nb\nc\nd\ne\nf\ng\nh"};
            char out[8][256];
            memset(out, 0x41, sizeof out);
            NSString *game = [@"Ω" stringByPaddingToLength:i+1 withString:@"Ω" startingAtIndex:0];
            dm_mac_l10n_apply_hq_texts(lines[i % 4], out, i % 11 == 0 ? NULL : game.UTF8String);
            fwrite(out, 1, sizeof out, stdout);
            putchar('\n');
        }
    }
}
