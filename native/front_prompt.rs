// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Main-thread Home and controller prompts. The host adds the returned +0
//! views within the caller's autorelease pool. The hierarchy owns its layers,
//! constraints, row callbacks and accessibility labels.
use crate::{
    front::{Point, Rect, Size, class, ns},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
};

type Ref = *const c_void;
const NIL: Id = null_mut();
const RESIZE: usize = 2 | 16; // NSViewWidthSizable | NSViewHeightSizable
const CENTER: isize = 1; // NSTextAlignmentCenter on Apple silicon
const VERTICAL: isize = 1;
const CENTER_X: isize = 9;
const TRUNCATE_TAIL: isize = 4;

#[repr(C)]
struct Insets {
    top: f64,
    left: f64,
    bottom: f64,
    right: f64,
}

#[repr(C)]
struct Transform {
    values: [f64; 16],
}

unsafe extern "C" {
    static NSFontWeightRegular: f64;
    static NSFontWeightMedium: f64;
    static NSFontWeightSemibold: f64;
    static NSFontWeightBold: f64;
    static NSFontAttributeName: Id;
    static NSAccessibilityButtonRole: Id;
    static NSAccessibilityGroupRole: Id;
    static kCALineCapRound: Id;
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn class_addMethod(cls: Id, selector: Id, imp: Ref, types: *const c_char) -> bool;
    fn objc_registerClassPair(cls: Id);
    fn objc_getAssociatedObject(object: Id, key: Ref) -> Id;
    fn objc_setAssociatedObject(object: Id, key: Ref, value: Id, policy: usize);
    fn objc_autorelease(object: Id) -> Id;
    fn objc_retain(object: Id) -> Id;
    fn NSPointInRect(point: Point, rect: Rect) -> bool;
    fn CGRectInset(rect: Rect, dx: f64, dy: f64) -> Rect;
    fn CGPathCreateWithEllipseInRect(rect: Rect, transform: Ref) -> Id;
    fn CGPathRelease(path: Id);
    fn CATransform3DMakeRotation(angle: f64, x: f64, y: f64, z: f64) -> Transform;
    fn CATransform3DMakeScale(x: f64, y: f64, z: f64) -> Transform;
    fn CATransform3DConcat(a: Transform, b: Transform) -> Transform;
}

fn scale(bounds: Rect) -> f64 {
    (bounds.size.height / 720.).clamp(1., 2.)
}

unsafe fn color(r: f64, g: f64, b: f64) -> Id {
    unsafe {
        send!(class(c"NSColor"), c"colorWithSRGBRed:green:blue:alpha:",
            f64 => r, f64 => g, f64 => b, f64 => 1.; Id)
    }
}
unsafe fn dark() -> Id {
    unsafe { color(0.055, 0.055, 0.06) }
}
unsafe fn cream() -> Id {
    unsafe { color(1., 0.94, 0.84) }
}
unsafe fn gray(white: f64, alpha: f64) -> Id {
    unsafe { send!(class(c"NSColor"), c"colorWithWhite:alpha:", f64 => white, f64 => alpha; Id) }
}
unsafe fn cg(color: Id) -> Id {
    unsafe { send!(color, c"CGColor"; Id) }
}
unsafe fn font(size: f64, weight: f64) -> Id {
    unsafe { send!(class(c"NSFont"), c"systemFontOfSize:weight:", f64 => size, f64 => weight; Id) }
}
unsafe fn auto_layout(view: Id) {
    unsafe { send!(view, c"setTranslatesAutoresizingMaskIntoConstraints:", bool => false; ()) }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_hq_label(
    text: Id,
    size: f64,
    weight: f64,
    color: Id,
    wrap: i32,
) -> Id {
    unsafe {
        let cls = class(c"NSTextField");
        let text = if text.is_null() { ns(c"") } else { text };
        let label = if wrap != 0 {
            send!(cls, c"wrappingLabelWithString:", Id => text; Id)
        } else {
            send!(cls, c"labelWithString:", Id => text; Id)
        };
        send!(label, c"setFont:", Id => font(size, weight); ());
        send!(label, c"setTextColor:", Id => color; ());
        send!(label, c"setAlignment:", isize => CENTER; ());
        auto_layout(label);
        label
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_hq_glyph(symbol: Id, fallback: Id, size: f64, color: Id) -> Id {
    unsafe {
        let images = class(c"NSImage");
        let lookup = |name: Id| {
            send!(images, c"imageWithSystemSymbolName:accessibilityDescription:",
                Id => name, Id => NIL; Id)
        };
        let image = if symbol.is_null() {
            NIL
        } else {
            lookup(symbol)
        };
        let image = if image.is_null() {
            lookup(fallback)
        } else {
            image
        };
        let config = send!(class(c"NSImageSymbolConfiguration"), c"configurationWithPointSize:weight:",
            f64 => size, f64 => NSFontWeightMedium; Id);
        let image = send!(image, c"imageWithSymbolConfiguration:", Id => config; Id);
        let image = if image.is_null() {
            objc_autorelease(send!(images, c"new"; Id))
        } else {
            image
        };
        let view = send!(class(c"NSImageView"), c"imageViewWithImage:", Id => image; Id);
        send!(view, c"setContentTintColor:", Id => color; ());
        auto_layout(view);
        view
    }
}

unsafe fn fit(text: Id, size: f64, room: f64) -> f64 {
    unsafe {
        let attrs = send!(class(c"NSDictionary"), c"dictionaryWithObject:forKey:",
            Id => font(size, NSFontWeightSemibold), Id => NSFontAttributeName; Id);
        let width = send!(text, c"sizeWithAttributes:", Id => attrs; Size).width;
        if width <= room {
            size
        } else {
            ((size * room / width * 10.).floor() / 10.).max(size * 0.7)
        }
    }
}

// The original caller passes an Objective-C block on its stack. Copy it
// into each clickable row, along with that row's index. No borrowed block
// or reference to the old menu may survive a rebuild.
#[repr(C)]
struct RowBlock {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(Id, isize),
}
static CLICK_KEY: u8 = 0;
static INDEX_KEY: u8 = 0;
const RETAIN_NONATOMIC: usize = 1;
const COPY_NONATOMIC: usize = 3;

unsafe extern "C" fn click(pill: Id, _: Id, event: Id) {
    unsafe {
        let block = objc_getAssociatedObject(pill, (&raw const CLICK_KEY).cast());
        if block.is_null() {
            return;
        }
        let point = send!(event, c"locationInWindow"; Point);
        let local = send!(pill, c"convertPoint:fromView:", Point => point, Id => NIL; Point);
        if NSPointInRect(local, send!(pill, c"bounds"; Rect)) {
            let number = objc_getAssociatedObject(pill, (&raw const INDEX_KEY).cast());
            let index = send!(number, c"integerValue"; isize);
            // An action can synchronously remove the last owner of this row.
            let keep = Owned(objc_retain(block));
            ((*keep.0.cast::<RowBlock>()).invoke)(keep.0, index);
        }
    }
}

unsafe extern "C" fn ignore(_: Id, _: Id, _: Id) {}

unsafe fn subclass(
    name: &CStr,
    events: &[&CStr],
    callback: unsafe extern "C" fn(Id, Id, Id),
) -> Id {
    unsafe {
        let existing = class(name);
        if !existing.is_null() {
            return existing;
        }
        let cls = objc_allocateClassPair(class(c"NSView"), name.as_ptr(), 0);
        assert!(!cls.is_null());
        for event in events {
            assert!(class_addMethod(
                cls,
                sel_registerName(event.as_ptr()),
                callback as Ref,
                c"v@:@".as_ptr()
            ));
        }
        objc_registerClassPair(cls);
        cls
    }
}

unsafe fn framed(cls: Id, bounds: Rect) -> Id {
    unsafe {
        let alloc = send!(cls, c"alloc"; Id);
        objc_autorelease(send!(alloc, c"initWithFrame:", Rect => bounds; Id))
    }
}

unsafe fn layer(view: Id) -> Id {
    unsafe {
        send!(view, c"setWantsLayer:", bool => true; ());
        send!(view, c"layer"; Id)
    }
}

// Keep clicks and magnification away from the paused game view.
unsafe fn scrim(bounds: Rect) -> Id {
    unsafe {
        let cls = subclass(
            c"HqScrim",
            &[
                c"mouseDown:",
                c"mouseDragged:",
                c"mouseUp:",
                c"rightMouseDown:",
                c"otherMouseDown:",
                c"magnifyWithEvent:",
            ],
            ignore,
        );
        let view = framed(cls, bounds);
        send!(view, c"setAutoresizingMask:", usize => RESIZE; ());
        send!(layer(view), c"setBackgroundColor:", Id => cg(gray(0., 0.6)); ());
        view
    }
}

unsafe fn array(items: &[Id]) -> Id {
    unsafe {
        send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => items.as_ptr(), usize => items.len(); Id)
    }
}
unsafe fn stack(items: &[Id], vertical: bool, gap: f64) -> Id {
    unsafe {
        let view = send!(class(c"NSStackView"), c"stackViewWithViews:", Id => array(items); Id);
        if vertical {
            send!(view, c"setOrientation:", isize => VERTICAL; ());
            send!(view, c"setAlignment:", isize => CENTER_X; ());
        }
        send!(view, c"setSpacing:", f64 => gap; ());
        view
    }
}
unsafe fn surface(view: Id, insets: Insets, background: Id, border: f64, k: f64) {
    unsafe {
        send!(view, c"setEdgeInsets:", Insets => insets; ());
        auto_layout(view);
        let l = layer(view);
        send!(l, c"setBackgroundColor:", Id => cg(background); ());
        send!(l, c"setCornerRadius:", f64 => 28. * k; ());
        send!(l, c"setBorderWidth:", f64 => 1.; ());
        send!(l, c"setBorderColor:", Id => cg(gray(1., border)); ());
    }
}
unsafe fn accessibility(view: Id, role: Id, text: Id) {
    unsafe {
        send!(view, c"setAccessibilityElement:", bool => true; ());
        send!(view, c"setAccessibilityRole:", Id => role; ());
        send!(view, c"setAccessibilityLabel:", Id => text; ());
    }
}
unsafe fn activate(constraints: &[Id]) {
    unsafe {
        send!(class(c"NSLayoutConstraint"), c"activateConstraints:", Id => array(constraints); ())
    }
}
unsafe fn width(view: Id, value: f64) -> Id {
    unsafe {
        send!(send!(view, c"widthAnchor"; Id), c"constraintEqualToConstant:", f64 => value; Id)
    }
}
unsafe fn max_width(view: Id, value: f64) -> Id {
    unsafe {
        send!(send!(view, c"widthAnchor"; Id), c"constraintLessThanOrEqualToConstant:", f64 => value; Id)
    }
}
unsafe fn height(view: Id, value: f64) -> Id {
    unsafe {
        send!(send!(view, c"heightAnchor"; Id), c"constraintEqualToConstant:", f64 => value; Id)
    }
}
unsafe fn center_x(view: Id, parent: Id) -> Id {
    unsafe {
        send!(send!(view, c"centerXAnchor"; Id), c"constraintEqualToAnchor:", Id => send!(parent, c"centerXAnchor"; Id); Id)
    }
}
unsafe fn center_y(view: Id, parent: Id) -> Id {
    unsafe {
        send!(send!(view, c"centerYAnchor"; Id), c"constraintEqualToAnchor:", Id => send!(parent, c"centerYAnchor"; Id); Id)
    }
}

enum Action {
    Prompt { fallback: &'static CStr },
    Menu { callback: Id, index: isize },
}

unsafe fn pill(action: Action, label: Id, symbol: Id, primary: bool, k: f64) -> Id {
    unsafe {
        let (w, fallback, alpha) = match action {
            Action::Prompt { fallback } => (220. * k, Some(fallback), 0.8),
            Action::Menu { .. } => (360. * k, primary.then_some(c"a.circle"), 0.85),
        };
        let fg = if primary { dark() } else { gray(1., alpha) };
        let glyph = 24. * k;
        let gap = 10. * k;
        let inset = 20. * k;
        let room = match action {
            Action::Prompt { .. } => w - 2. * inset - glyph - gap,
            Action::Menu { .. } => w - 2. * inset - if primary { glyph + gap } else { 0. },
        };
        let label_view = feo_hq_label(
            label,
            fit(label, 22. * k, room),
            NSFontWeightSemibold,
            fg,
            0,
        );
        send!(label_view, c"setLineBreakMode:", isize => TRUNCATE_TAIL; ());
        send!(label_view, c"setContentCompressionResistancePriority:forOrientation:", f32 => 250., isize => 0; ());
        let row = if let Some(name) = fallback {
            stack(
                &[feo_hq_glyph(symbol, ns(name), glyph, fg), label_view],
                false,
                gap,
            )
        } else {
            stack(&[label_view], false, gap)
        };
        auto_layout(row);
        let menu = matches!(action, Action::Menu { .. });
        let cls = if menu {
            subclass(c"HqMenuPill", &[c"mouseUp:"], click)
        } else {
            class(c"NSView")
        };
        let view = objc_autorelease(send!(cls, c"new"; Id));
        auto_layout(view);
        if let Action::Menu { callback, index } = action
            && !callback.is_null()
        {
            let number = send!(class(c"NSNumber"), c"numberWithInteger:", isize => index; Id);
            objc_setAssociatedObject(
                view,
                (&raw const INDEX_KEY).cast(),
                number,
                RETAIN_NONATOMIC,
            );
            objc_setAssociatedObject(
                view,
                (&raw const CLICK_KEY).cast(),
                callback,
                COPY_NONATOMIC,
            );
        }
        let l = layer(view);
        send!(l, c"setCornerRadius:", f64 => 28. * k; ());
        if primary || menu {
            let fill = if primary { cream() } else { gray(1., 0.06) };
            send!(l, c"setBackgroundColor:", Id => cg(fill); ());
        }
        send!(view, c"addSubview:", Id => row; ());
        activate(&[
            width(view, w),
            height(view, 56. * k),
            center_x(row, view),
            center_y(row, view),
            max_width(row, w - 2. * inset),
        ]);
        accessibility(view, NSAccessibilityButtonRole, label);
        if menu {
            send!(view, c"setAccessibilitySelected:", bool => primary; ());
        }
        view
    }
}

unsafe fn heading(text: Id, k: f64) -> Id {
    unsafe {
        feo_hq_label(
            text,
            34. * k,
            NSFontWeightBold,
            send!(class(c"NSColor"), c"whiteColor"; Id),
            1,
        )
    }
}

unsafe fn mount(parent: Id, card: Id, title: Id, label: Id, note: Id, k: f64) {
    unsafe {
        let bottom = if note.is_null() { 40. } else { 36. };
        let insets = Insets {
            top: 40. * k,
            left: 48. * k,
            bottom: bottom * k,
            right: 48. * k,
        };
        surface(card, insets, color(0.1, 0.1, 0.11), 0.1, k);
        send!(parent, c"addSubview:", Id => card; ());
        let w = 600. * k;
        // Two 48-point insets, preserving the fused subtraction on arm64.
        let text_width = (-96.0_f64).mul_add(k, w);
        let mut constraints = [
            center_x(card, parent),
            center_y(card, parent),
            width(card, w),
            max_width(label, text_width),
            NIL,
        ];
        if note.is_null() {
            activate(&constraints[..4]);
        } else {
            constraints[4] = max_width(note, text_width);
            activate(&constraints);
        }
        accessibility(parent, NSAccessibilityGroupRole, title);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_hq_card_view(
    bounds: Rect,
    title: Id,
    note: Id,
    quit: Id,
    cancel: Id,
    a: Id,
    b: Id,
    primary: i32,
) -> Id {
    let k = scale(bounds);
    unsafe {
        let parent = scrim(bounds);
        let label = heading(title, k);
        let note = feo_hq_label(note, 20. * k, NSFontWeightRegular, gray(1., 0.6), 1);
        let ok = pill(
            Action::Prompt {
                fallback: c"a.circle",
            },
            quit,
            a,
            primary != 0,
            k,
        );
        let back = pill(
            Action::Prompt {
                fallback: c"b.circle",
            },
            cancel,
            b,
            false,
            k,
        );
        let actions = stack(&[ok, back], false, 16. * k);
        auto_layout(actions);
        let card = stack(&[label, note, actions], true, 14. * k);
        send!(card, c"setCustomSpacing:afterView:", f64 => 32. * k, Id => note; ());
        mount(parent, card, title, label, note, k);
        parent
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_hq_menu_view_click(
    bounds: Rect,
    title: Id,
    labels: Id,
    selected: isize,
    symbol: Id,
    callback: Id,
) -> Id {
    let k = scale(bounds);
    unsafe {
        let parent = scrim(bounds);
        let label = heading(title, k);
        let count = send!(labels, c"count"; usize);
        let mut rows = Vec::with_capacity(count);
        for i in 0..count {
            let text = send!(labels, c"objectAtIndex:", usize => i; Id);
            let index = i as isize;
            rows.push(pill(
                Action::Menu { callback, index },
                text,
                symbol,
                index == selected,
                k,
            ));
        }
        let list = stack(&rows, true, 12. * k);
        auto_layout(list);
        let card = stack(&[label, list], true, 28. * k);
        mount(parent, card, title, label, NIL, k);
        parent
    }
}

// The indicator is a pair of circles. Reflect the progress arc after rotating
// its origin to the top so the stroke advances clockwise in an AppKit view.
unsafe fn ring(k: f64) -> (Id, Id) {
    let diameter = 26. * k;
    let line = 3.5 * k;
    let frame = Rect {
        origin: Point { x: 0., y: 0. },
        size: Size {
            width: diameter,
            height: diameter,
        },
    };
    unsafe {
        let view = framed(class(c"NSView"), frame);
        let host = layer(view);
        auto_layout(view);
        let inside = CGRectInset(frame, line / 2., line / 2.);
        let circle = CGPathCreateWithEllipseInRect(inside, null());
        let cls = class(c"CAShapeLayer");
        let track = send!(cls, c"layer"; Id);
        let progress = send!(cls, c"layer"; Id);
        for shape in [track, progress] {
            send!(shape, c"setFrame:", Rect => frame; ());
            send!(shape, c"setPath:", Id => circle; ());
            send!(shape, c"setFillColor:", Id => cg(send!(class(c"NSColor"), c"clearColor"; Id)); ());
            send!(shape, c"setLineWidth:", f64 => line; ());
            send!(host, c"addSublayer:", Id => shape; ());
        }
        CGPathRelease(circle);
        send!(track, c"setStrokeColor:", Id => cg(gray(1., 0.18)); ());
        send!(progress, c"setStrokeColor:", Id => cg(cream()); ());
        send!(progress, c"setLineCap:", Id => kCALineCapRound; ());
        send!(progress, c"setStrokeEnd:", f64 => 0.; ());
        let rotation = CATransform3DMakeRotation(std::f64::consts::FRAC_PI_2, 0., 0., 1.);
        let transform = CATransform3DConcat(rotation, CATransform3DMakeScale(-1., 1., 1.));
        send!(progress, c"setTransform:", Transform => transform; ());
        activate(&[width(view, diameter), height(view, diameter)]);
        (view, progress)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_hq_hold_view(bounds: Rect, label: Id, ring_out: *mut Id) -> Id {
    let k = scale(bounds);
    unsafe {
        let (circle, progress) = ring(k);
        let text = feo_hq_label(label, 20. * k, NSFontWeightSemibold, gray(1., 0.9), 0);
        let pill = stack(&[circle, text], false, 12. * k);
        let insets = Insets {
            top: 0.,
            left: 18. * k,
            bottom: 0.,
            right: 24. * k,
        };
        let background = send!(dark(), c"colorWithAlphaComponent:", f64 => 0.92; Id);
        surface(pill, insets, background, 0.12, k);
        let host = framed(class(c"NSView"), bounds);
        send!(host, c"setAutoresizingMask:", usize => RESIZE; ());
        send!(host, c"addSubview:", Id => pill; ());
        let top = send!(pill, c"topAnchor"; Id);
        let host_top = send!(host, c"topAnchor"; Id);
        activate(&[
            center_x(pill, host),
            send!(top, c"constraintEqualToAnchor:constant:", Id => host_top, f64 => 40. * k; Id),
            height(pill, 56. * k),
        ]);
        ring_out.write(progress);
        host
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_hq_hold_set(ring: Id, fill: f64) {
    unsafe {
        let transaction = class(c"CATransaction");
        send!(transaction, c"begin"; ());
        send!(transaction, c"setDisableActions:", bool => true; ());
        send!(ring, c"setStrokeEnd:", f64 => fill; ());
        send!(transaction, c"commit"; ());
    }
}
