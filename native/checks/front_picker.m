// Foundation-only controls for both builds. ARC copies the real completion
// blocks. The fixture keeps only weak references to the two pending panels.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <sys/stat.h>

extern BOOL fixture_exists(NSString *, BOOL *);
extern BOOL fixture_bin(void);
extern BOOL fixture_window(void);
extern int fixture_panel(NSString *, NSString *, NSString *, NSString *, BOOL, BOOL);
extern void fixture_alert(NSString *, NSString *, NSString *);
extern void fixture_focus(void);

typedef NSInteger NSModalResponse;
enum { NSModalResponseOK = 1 };
NSString *const UTTypeData = @"data";
static void (^pending[2])(NSModalResponse);

@interface Picker : NSObject
@property(copy) NSString *message, *prompt, *messageText, *informativeText, *button, *path;
@property(strong) Picker *directoryURL, *URL;
@property(copy) NSArray *allowedContentTypes;
@property BOOL allowsMultipleSelection, canChooseDirectories, isFileURL;
@end
static __weak Picker *panels[2];

@implementation Picker
+ (instancetype)defaultManager { return [Picker new]; }
- (BOOL)fileExistsAtPath:(NSString *)path isDirectory:(BOOL *)dir {
    return fixture_exists(path, dir);
}
+ (instancetype)fileURLWithPath:(NSString *)path isDirectory:(BOOL)dir {
    assert(dir);
    Picker *url = [Picker new];
    url.path = path;
    return url;
}
+ (id)typeWithFilenameExtension:(NSString *)ext {
    assert([ext isEqualToString:@"bin"]);
    return fixture_bin() ? ext : nil;
}
+ (void)makeKeyWindow { fixture_focus(); }
- (id)addButtonWithTitle:(NSString *)title { self.button = title; return nil; }
- (NSModalResponse)runModal {
    fixture_alert(self.messageText, self.informativeText, self.button);
    return 1;
}
+ (instancetype)openPanel {
    Picker *panel = [Picker new];
    panel.allowsMultipleSelection = panel.canChooseDirectories = YES;
    return panel;
}
- (void)beginWithCompletionHandler:(void (^)(NSModalResponse))block {
    int i = fixture_panel(self.message, self.prompt, self.directoryURL.path,
                          [self.allowedContentTypes componentsJoinedByString:@","],
                          self.allowsMultipleSelection, self.canChooseDirectories);
    assert(i >= 0 && i < 2 && !pending[i]);
    panels[i] = self;
    pending[i] = block;
}
@end

void fixture_complete(int i, NSModalResponse response, int kind, NSString *path) {
    @autoreleasepool {
        assert(panels[i] && pending[i]);
        if (kind) {
            Picker *url = [Picker new];
            url.isFileURL = kind == 1;
            url.path = path;
            panels[i].URL = url;
        }
        void (^handler)(NSModalResponse) = pending[i];
        pending[i] = nil;
        handler(response);
    }
    assert(!panels[i]);
}

void fixture_metadata(struct stat *st, mode_t mode, off_t size) {
    *st = (struct stat){.st_mode = mode, .st_size = size};
}

#ifdef REFERENCE
extern char *fixture_getenv(const char *);
extern int fixture_lstat(const char *, struct stat *), fixture_access(const char *, int);
extern int dm_amiibo_scan(const char *);
extern NSString *dm_mac_menu_str(const char *, NSString *);
#define g_win (fixture_window() ? Picker.class : nil)
#define NSFileManager Picker
#define NSAlert Picker
#define NSURL Picker
#define NSOpenPanel Picker
#define UTType Picker
#define getenv fixture_getenv
#define lstat fixture_lstat
#define access fixture_access
#include "picker.inc"

NSString *directory(void) { return dm_mac_amiibo_dir(); }
void choose(NSString *path) { dm_mac_amiibo_scan_path(path); }
void open_panel(void) { dm_mac_amiibo_open_panel(); }
#endif
