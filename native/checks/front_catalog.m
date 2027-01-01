// Foundation-only doubles needed to compile the pinned menu delegate. Rust
// supplies all directory entries, host state, callbacks and comparisons.
#import <Foundation/Foundation.h>
#include <assert.h>
enum { NSEventModifierFlagCommand = 1 << 20, NSEventModifierFlagShift = 1 << 17 };
@class NSMenu;
@protocol NSMenuDelegate
- (void)menuNeedsUpdate:(NSMenu *)menu;
@end
@interface NSMenuItem : NSObject
@property(copy) NSString *title, *keyEquivalent;
@property SEL action;
@property NSUInteger keyEquivalentModifierMask;
@property(weak) id target;
@property(strong) NSMenu *submenu;
@property(strong) id representedObject;
@property BOOL enabled;
@end
@implementation NSMenuItem
+ (instancetype)separatorItem { return [self new]; }
@end
@interface NSMenu : NSObject
@property(copy) NSString *title;
@property(strong) NSMutableArray<NSMenuItem *> *items;
@property(weak) id<NSMenuDelegate> delegate;
@property BOOL autoenablesItems;
@end
@implementation NSMenu
- (instancetype)initWithTitle:(NSString *)s {
    if ((self = [super init])) {
        _title = [s copy];
        _items = [NSMutableArray new];
        _autoenablesItems = YES;
    }
    return self;
}
- (void)removeAllItems { [_items removeAllObjects]; }
- (void)addItem:(NSMenuItem *)item { [_items addObject:item]; }
- (NSMenuItem *)addItemWithTitle:(NSString *)title action:(SEL)action keyEquivalent:(NSString *)key {
    assert(title && key);
    NSMenuItem *item = [NSMenuItem new];
    item.title = title;
    item.keyEquivalent = key;
    item.action = action;
    item.enabled = YES;
    [self addItem:item];
    return item;
}
@end

@interface CatalogURL : NSObject
@property(copy) NSString *path;
@property(strong) NSNumber *regular;
@end
@implementation CatalogURL
+ (instancetype)fileURLWithPath:(NSString *)path isDirectory:(BOOL)isDir {
    assert(isDir && [path isEqual:@"fixture"]);
    return [self new];
}
- (NSString *)pathExtension { return _path.pathExtension; }
- (NSString *)lastPathComponent { return _path.lastPathComponent; }
- (NSString *)URLByDeletingPathExtension { return _path.stringByDeletingPathExtension; }
- (BOOL)getResourceValue:(NSNumber **)out forKey:(NSString *)key error:(NSError **)error {
    assert(out && !error && [key isEqual:NSURLIsRegularFileKey]);
    *out = _regular;
    return _regular != nil;
}
@end
extern NSArray *fixture_entries(void);
@interface CatalogManager : NSObject
@end
@implementation CatalogManager
+ (instancetype)defaultManager { return [self new]; }
- (NSArray *)contentsOfDirectoryAtURL:(CatalogURL *)url includingPropertiesForKeys:(NSArray *)keys
                              options:(NSUInteger)options error:(NSError **)error {
    assert(url && [keys isEqual:@[NSURLIsRegularFileKey]]);
    assert(options == NSDirectoryEnumerationSkipsHiddenFiles && !error);
    return fixture_entries();
}
@end

extern int dm_game_imports(const char *), dm_amiibo_name(char *, size_t);
extern NSString *dm_mac_amiibo_dir(void);
extern void dm_mac_amiibo_open_panel(void), dm_mac_amiibo_scan_path(NSString *);
extern void dm_mac_l10n_apply(NSMenu *), dm_amiibo_remove(void);
#define NSFileManager CatalogManager
#define NSURL CatalogURL
#define DmAmiiboMenuDelegate ReferenceCatalogDelegate
#include "delegate.inc"
void reference_catalog(NSMenu *bar) {
#include "registration.inc"
}
extern void compare_catalog(void);
int main(void) { @autoreleasepool { compare_catalog(); } }
