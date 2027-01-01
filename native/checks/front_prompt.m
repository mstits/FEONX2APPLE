// SPDX-License-Identifier: MIT
// Use the SDK declarations for constants and the real ABI. The view doubles
// record the layout without loading AppKit or starting Core Animation.
#import <AppKit/AppKit.h>
#import <QuartzCore/CATransform3D.h>
#include <assert.h>

#define CONSTANT(name, value) __typeof__(name) name = value
CONSTANT(NSFontWeightSemibold, 0.30);
CONSTANT(NSFontWeightRegular, 0.0);
CONSTANT(NSFontWeightMedium, 0.23);
CONSTANT(NSFontWeightBold, 0.40);
CONSTANT(NSFontAttributeName, @"NSFont");
CONSTANT(NSAccessibilityButtonRole, @"AXButton");
CONSTANT(NSAccessibilityGroupRole, @"AXGroup");
NSString *const kCALineCapRound = @"round";

static int transaction, fills;
@interface PromptNode : NSObject
@property(nonatomic) NSRect frame, ellipse, bounds;
@property(nonatomic) NSPoint locationInWindow;
@property(nonatomic) NSEdgeInsets edgeInsets;
@property(nonatomic) CATransform3D transform;
@property(nonatomic) NSUInteger autoresizingMask;
@property(nonatomic) NSInteger kind, orientation, alignment, lineBreakMode;
@property(nonatomic) BOOL wantsLayer, translatesAutoresizingMaskIntoConstraints;
@property(nonatomic) BOOL accessibilityElement, accessibilitySelected;
@property(nonatomic) CGFloat size, weight, spacing, customSpacing, cornerRadius, borderWidth, lineWidth, strokeEnd;
@property(nonatomic) float resistance;
@property(nonatomic, strong) PromptNode *font, *textColor, *contentTintColor;
@property(nonatomic, weak) PromptNode *parent;
@property(nonatomic, copy) NSString *text, *accessibilityRole, *accessibilityLabel;
@property(nonatomic, copy) NSString *backgroundColor, *borderColor, *strokeColor, *fillColor, *lineCap;
@property(nonatomic, strong) NSMutableArray *children, *constraints;
@property(nonatomic, readonly) PromptNode *layer, *widthAnchor, *heightAnchor, *topAnchor, *centerXAnchor, *centerYAnchor;
@property(nonatomic, readonly) NSString *CGColor;
- (void)setPath:(CGPathRef)path;
@end

@implementation PromptNode
- (instancetype)init {
    self = [super init];
    _translatesAutoresizingMaskIntoConstraints = YES;
    _children = [NSMutableArray array];
    _constraints = [NSMutableArray array];
    return self;
}
- (instancetype)initWithFrame:(NSRect)r { self = [self init]; _frame = r; return self; }
- (void)addSubview:(PromptNode *)child { child.parent = self; [_children addObject:child]; }
- (void)addSublayer:(PromptNode *)child { [self addSubview:child]; }
+ (instancetype)stackViewWithViews:(NSArray *)items {
    PromptNode *v = [self new];
    v.kind = 4;
    for (PromptNode *item in items) [v addSubview:item];
    return v;
}
- (void)setCustomSpacing:(CGFloat)gap afterView:(PromptNode *)v { assert(v.parent == self); v.customSpacing = gap; }
- (void)setContentCompressionResistancePriority:(float)priority forOrientation:(NSInteger)axis {
    assert(priority == NSLayoutPriorityDefaultLow && axis == NSLayoutConstraintOrientationHorizontal);
    _resistance = priority;
}
+ (instancetype)node:(NSString *)text kind:(NSInteger)kind {
    PromptNode *v = [self new];
    v.text = text;
    v.kind = kind;
    return v;
}
+ (instancetype)labelWithString:(NSString *)s { return [self node:s kind:1]; }
+ (instancetype)wrappingLabelWithString:(NSString *)s { return [self node:s kind:2]; }
+ (instancetype)systemFontOfSize:(CGFloat)size weight:(CGFloat)weight {
    PromptNode *font = [self new];
    font.size = size;
    font.weight = weight;
    return font;
}
+ (instancetype)configurationWithPointSize:(CGFloat)s weight:(CGFloat)w { return [self systemFontOfSize:s weight:w]; }
+ (instancetype)imageWithSystemSymbolName:(NSString *)name accessibilityDescription:(NSString *)desc {
    assert(!desc);
    return [name hasPrefix:@"missing"] ? nil : [self node:name kind:3];
}
- (instancetype)imageWithSymbolConfiguration:(PromptNode *)config { self.font = config; return self; }
+ (instancetype)imageViewWithImage:(PromptNode *)image { assert(image); image.kind = 3; return image; }
+ (instancetype)colorWithSRGBRed:(CGFloat)r green:(CGFloat)g blue:(CGFloat)b alpha:(CGFloat)a {
    return [self node:[NSString stringWithFormat:@"%.17g %.17g %.17g %.17g", r, g, b, a] kind:0];
}
+ (instancetype)colorWithWhite:(CGFloat)w alpha:(CGFloat)a { return [self colorWithSRGBRed:w green:w blue:w alpha:a]; }
+ (instancetype)whiteColor { return [self colorWithWhite:1 alpha:1]; }
+ (instancetype)clearColor { return [self colorWithWhite:0 alpha:0]; }
- (instancetype)colorWithAlphaComponent:(CGFloat)a {
    return [PromptNode node:[NSString stringWithFormat:@"%@ %.17g", _text, a] kind:0];
}
- (NSString *)CGColor { return _text; }
+ (instancetype)layer {
    PromptNode *shape = [self node:nil kind:5];
    shape.strokeEnd = 1;
    return shape;
}
- (instancetype)layer { return self; }
- (void)setPath:(CGPathRef)p {
    assert(p && !CGPathIsRect(p, NULL));
    _ellipse = CGPathGetPathBoundingBox(p);
}
- (void)setStrokeEnd:(CGFloat)fill {
    if (transaction) { assert(transaction == 2); fills++; }
    _strokeEnd = fill;
}
+ (void)begin { assert(!transaction); transaction = 1; }
+ (void)setDisableActions:(BOOL)disabled { assert(disabled && transaction == 1); transaction++; }
+ (void)commit { assert(transaction == 2); transaction = 0; }
- (NSPoint)convertPoint:(NSPoint)point fromView:(id)other {
    assert(!other);
    return NSMakePoint(point.x - 17, point.y + 23);
}

// Record activated anchors by role, independently of construction order.
#define ANCHOR(name) - (PromptNode *)name { PromptNode *a = [PromptNode node:@#name kind:0]; a.parent = self; return a; }
ANCHOR(widthAnchor)
ANCHOR(heightAnchor)
ANCHOR(topAnchor)
ANCHOR(centerXAnchor)
ANCHOR(centerYAnchor)
- (id)constraintEqualToConstant:(CGFloat)n { return @[self, @"=", @(n)]; }
- (id)constraintLessThanOrEqualToConstant:(CGFloat)n { return @[self, @"<=", @(n)]; }
- (id)constraintEqualToAnchor:(PromptNode *)anchor constant:(CGFloat)n { return @[self, anchor, @(n)]; }
- (id)constraintEqualToAnchor:(PromptNode *)anchor { return [self constraintEqualToAnchor:anchor constant:0]; }
+ (void)activateConstraints:(NSArray *)constraints {
    for (NSArray *c in constraints) {
        PromptNode *from = c[0];
        id to = c[1];
        if ([to isKindOfClass:PromptNode.class]) {
            PromptNode *anchor = to;
            assert(anchor.parent && from.parent.parent == anchor.parent);
            to = anchor.text;
        }
        [from.parent.constraints addObject:[NSString stringWithFormat:@"%@ %@ %.17g", from.text, to, [c[2] doubleValue]]];
    }
}
- (NSString *)anchors { return [[_constraints sortedArrayUsingSelector:@selector(compare:)] componentsJoinedByString:@";"]; }
@end

@implementation NSString (PromptMeasurement)
- (NSSize)sizeWithAttributes:(NSDictionary *)attributes {
    PromptNode *font = attributes[NSFontAttributeName];
    assert(font && font.weight == NSFontWeightSemibold);
    return NSMakeSize(self.length * font.size * 0.55, font.size);
}
@end

#ifdef REFERENCE
#define NSView PromptNode
#define NSColor PromptNode
#define NSFont PromptNode
#define NSTextField PromptNode
#define NSImage PromptNode
#define NSImageView PromptNode
#define NSImageSymbolConfiguration PromptNode
#define NSStackView PromptNode
#define NSLayoutConstraint PromptNode
#define CAShapeLayer PromptNode
#define CATransaction PromptNode
#define NSEvent PromptNode
#include "prompt.inc"
PromptNode *feo_hq_card_view(NSRect r, NSString *t, NSString *n, NSString *yes, NSString *no,
                            NSString *a, NSString *b, int on) {
    return hq_card_view(r, t, n, yes, no, a, b, on);
}
PromptNode *feo_hq_hold_view(NSRect r, NSString *label, PromptNode **ring) { return hq_hold_view(r, label, ring); }
void feo_hq_hold_set(PromptNode *ring, double fill) { hq_hold_set(ring, fill); }
PromptNode *feo_hq_label(NSString *s, double size, double w, PromptNode *fg, int wrap) {
    return hq_label(s, size, w, fg, wrap);
}
PromptNode *feo_hq_glyph(NSString *s, NSString *fallback, double size, PromptNode *fg) {
    return hq_glyph(s, fallback, size, fg);
}
#define feo_hq_menu_view_click hq_menu_view_click
#else
extern PromptNode *feo_hq_menu_view_click(NSRect, id, id, NSInteger, id, void (^)(NSInteger));
#endif

// Run the clicks after the block's creating scope and autorelease pool
// have ended. The rows must keep the capture alive until they are released.
extern void clicked(NSInteger);
extern void trial(unsigned);
static __weak NSObject *owner;
PromptNode *build_menu(NSRect bounds, NSString *title, NSArray *rows, NSInteger selected, NSString *symbol, bool enabled) {
    PromptNode *menu;
    @autoreleasepool {
        NSObject *token = [NSObject new];
        owner = token;
        void (^callback)(NSInteger) = ^(NSInteger i) { assert(owner == token); clicked(i); };
        menu = feo_hq_menu_view_click(bounds, title, rows, selected, symbol, enabled ? callback : nil);
    }
    assert(!!owner == (enabled && rows.count));
    return menu;
}
int main(void) {
    for (unsigned i = 0; i < 320; i++) {
        fills = 0;
        @autoreleasepool { trial(i); }
        assert(!owner && !transaction && fills == 4);
    }
    return 0;
}
