//! Inspect complete mock layouts, including anchor targets, accessibility,
//! font fitting, symbol choice and the ring's geometry. Both implementations
//! use the same Rust trials and Foundation object graph.
#[cfg(not(reference))]
#[path = "../front_prompt.rs"]
mod front_prompt;
#[path = "../metal_library.rs"]
pub mod metal_library;

pub mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Point {
        pub x: f64,
        pub y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Size {
        pub width: f64,
        pub height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Rect {
        pub origin: Point,
        pub size: Size,
    }

    pub fn ns(text: &CStr) -> Id {
        unsafe { string(text) }
    }

    pub fn class(name: &CStr) -> Id {
        let name = match name.to_bytes() {
            b"NSView"
            | b"NSColor"
            | b"NSFont"
            | b"NSTextField"
            | b"NSImage"
            | b"NSImageView"
            | b"NSImageSymbolConfiguration"
            | b"NSStackView"
            | b"NSLayoutConstraint"
            | b"CAShapeLayer"
            | b"CATransaction"
            | b"NSEvent" => c"PromptNode",
            _ => name,
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
}

use front::{Point, Rect, Size, class, ns};
use metal_library::{Id, Owned, objc_msgSend, sel_registerName, send};
use std::{
    ffi::{CStr, CString, c_char},
    ptr::null_mut,
    sync::atomic::{AtomicIsize, Ordering::Relaxed},
};

#[repr(C)]
#[derive(Debug)]
struct Insets([f64; 4]);

#[repr(C)]
struct Transform([f64; 16]);

// The path and its insets use pure Core Graphics geometry. Model the three
// CATransform3D operations here without starting Core Animation.
#[unsafe(export_name = "CATransform3DMakeScale")]
extern "C" fn scale(x: f64, y: f64, z: f64) -> Transform {
    let mut m = [0.; 16];
    m[0] = x;
    m[5] = y;
    m[10] = z;
    m[15] = 1.;
    Transform(m)
}

#[unsafe(export_name = "CATransform3DMakeRotation")]
extern "C" fn rotate(angle: f64, x: f64, y: f64, z: f64) -> Transform {
    assert_eq!((x, y, z), (0., 0., 1.));
    let mut rotation = scale(angle.cos(), angle.cos(), 1.);
    rotation.0[1] = angle.sin();
    rotation.0[4] = -angle.sin();
    rotation
}

#[unsafe(export_name = "CATransform3DConcat")]
extern "C" fn concat(a: Transform, b: Transform) -> Transform {
    Transform(std::array::from_fn(|index| {
        let (row, column) = (index / 4, index % 4);
        (0..4).map(|k| a.0[4 * row + k] * b.0[4 * k + column]).sum()
    }))
}

unsafe extern "C" {
    fn feo_hq_card_view(
        rect: Rect,
        title: Id,
        note: Id,
        yes: Id,
        no: Id,
        a: Id,
        b: Id,
        primary: i32,
    ) -> Id;
    fn feo_hq_label(text: Id, size: f64, weight: f64, color: Id, wrap: i32) -> Id;
    fn feo_hq_glyph(symbol: Id, fallback: Id, size: f64, color: Id) -> Id;
    fn feo_hq_hold_view(rect: Rect, label: Id, ring: *mut Id) -> Id;
    fn feo_hq_hold_set(ring: Id, fill: f64);
    fn build_menu(
        rect: Rect,
        title: Id,
        labels: Id,
        selected: isize,
        symbol: Id,
        enabled: bool,
    ) -> Id;
    fn NSPointInRect(point: Point, rect: Rect) -> bool;
}

fn text(s: &str) -> Id {
    ns(&CString::new(s).unwrap())
}

unsafe fn value(v: Id) -> String {
    if v.is_null() {
        return "-".into();
    }
    unsafe {
        let ptr = send!(v, c"UTF8String"; *const c_char);
        CStr::from_ptr(ptr).to_str().unwrap().to_owned()
    }
}

unsafe fn children(v: Id) -> Vec<Id> {
    unsafe {
        let items = send!(v, c"children"; Id);
        (0..send!(items, c"count"; usize))
            .map(|i| send!(items, c"objectAtIndex:", usize => i; Id))
            .collect()
    }
}

unsafe fn tree(v: Id, depth: usize) {
    assert!(!v.is_null() && depth < 10);
    unsafe {
        let kind = send!(v, c"kind"; isize);
        let flags = [
            send!(v,c"wantsLayer";bool),
            send!(v,c"translatesAutoresizingMaskIntoConstraints";bool),
            send!(v,c"accessibilityElement";bool),
            send!(v,c"accessibilitySelected";bool),
        ];
        let style = [
            send!(v,c"autoresizingMask";usize),
            send!(v,c"orientation";isize) as usize,
            send!(v,c"alignment";isize) as usize,
            send!(v,c"lineBreakMode";isize) as usize,
        ];
        let geometry = [
            send!(v,c"spacing";f64),
            send!(v,c"customSpacing";f64),
            send!(v,c"cornerRadius";f64),
            send!(v,c"borderWidth";f64),
        ];
        println!(
            "node {depth} {kind} {flags:?} {style:?} {geometry:?} {:?} {:?}",
            send!(v,c"frame"; Rect),
            send!(v,c"edgeInsets"; Insets)
        );
        println!(
            "layout {:?} {:?} {:?} {:?} {:?}",
            value(send!(v,c"anchors";Id)),
            value(send!(v,c"accessibilityLabel";Id)),
            value(send!(v,c"accessibilityRole";Id)),
            value(send!(v,c"backgroundColor";Id)),
            value(send!(v,c"borderColor";Id))
        );
        if (1..=3).contains(&kind) {
            let font = send!(v,c"font";Id);
            let color = send!(v,c"textColor";Id);
            let tint = send!(v,c"contentTintColor";Id);
            println!(
                "text {:?} {:?} {:?} {:?} {:?} {:?}",
                value(send!(v,c"text";Id)),
                send!(font,c"size";f64),
                send!(font,c"weight";f64),
                send!(v,c"resistance";f32),
                value(send!(color,c"CGColor";Id)),
                value(send!(tint,c"CGColor";Id))
            );
        }
        if kind == 5 {
            println!(
                "shape {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
                send!(v,c"ellipse"; Rect),
                send!(v,c"lineWidth";f64),
                send!(v,c"strokeEnd";f64),
                value(send!(v,c"lineCap";Id)),
                value(send!(v,c"strokeColor";Id)),
                value(send!(v,c"fillColor";Id)),
                send!(v,c"transform";Transform).0
            );
        }
        for child in children(v) {
            tree(child, depth + 1);
        }
    }
}

static CLICK: AtomicIsize = AtomicIsize::new(-1);
#[unsafe(no_mangle)]
extern "C" fn clicked(index: isize) {
    assert_eq!(CLICK.swap(index, Relaxed), -1);
}

unsafe fn scrim(root: Id, event: Id) {
    unsafe {
        send!(root, c"mouseDown:", Id => event; ());
        send!(root, c"mouseDragged:", Id => event; ());
        send!(root, c"mouseUp:", Id => event; ());
        send!(root, c"rightMouseDown:", Id => event; ());
        send!(root, c"otherMouseDown:", Id => event; ());
        send!(root, c"magnifyWithEvent:", Id => event; ());
        assert_eq!(CLICK.load(Relaxed), -1);
    }
}

unsafe fn clicks(menu: Id, event: Id, count: usize, selected: isize, enabled: bool) {
    unsafe {
        let card = children(menu)[0];
        let list = children(card)[1];
        let rows = children(list);
        assert_eq!(rows.len(), count);
        for (i, row) in rows.into_iter().enumerate() {
            assert_eq!(
                send!(row,c"accessibilitySelected";bool),
                selected == i as isize
            );
            let bounds = Rect {
                origin: Point { x: -5.25, y: 3.125 },
                size: Size {
                    width: 360. + i as f64,
                    height: 56.,
                },
            };
            send!(row,c"setBounds:",Rect => bounds; ());
            let mut hits = 0;
            for x in [
                -0.25,
                0.,
                0.25,
                180.,
                bounds.size.width - 0.25,
                bounds.size.width,
            ] {
                for y in [-0.25, 0., 28., 55.75, 56., 56.25] {
                    let local = Point {
                        x: x + bounds.origin.x,
                        y: y + bounds.origin.y,
                    };
                    let point = Point {
                        x: local.x + 17.,
                        y: local.y - 23.,
                    };
                    send!(event,c"setLocationInWindow:",Point => point; ());
                    send!(row,c"mouseUp:",Id => event; ());
                    let hit = enabled && NSPointInRect(local, bounds);
                    assert_eq!(CLICK.swap(-1, Relaxed), if hit { i as isize } else { -1 });
                    hits += usize::from(hit);
                }
            }
            println!("row {i} hits {hits}");
        }
    }
}

fn symbol(n: u32) -> Id {
    match n % 4 {
        0 => null_mut(),
        1 => ns(c"missing"),
        _ => text(&format!("button{n}.circle")),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn trial(i: u32) {
    let height = match i {
        0 => 0.,
        1 => 720.,
        2 => 1440.,
        3 => 2160.,
        _ => 525. + f64::from((i * 173) % 1138) + 0.25,
    };
    let rect = Rect {
        origin: Point {
            x: f64::from(i % 13),
            y: -f64::from(i % 11),
        },
        size: Size {
            width: f64::from(640 + i * 3),
            height,
        },
    };
    let title = text(&format!("Test {i}"));
    let note = text(&format!("Line {i}\nCheck again"));
    let a = symbol(i);
    let b = symbol(i / 4);
    let primary = (i % 3) as i32;
    let size = 8. + f64::from(i) / 8.;
    let weight = f64::from(i % 13) / 10. - 0.6;
    let count = if i.is_multiple_of(43) {
        0
    } else {
        2 + i as usize % 5
    };
    let selected = (i as isize % (count as isize + 2)) - 1;
    // The first two labels also serve as the actions in the card,
    // including for the empty-menu cases.
    let labels: Vec<Id> = (0..count.max(2))
        .map(|j| text(&format!("{} {i}", "ab".repeat((i as usize + j * 7) % 24))))
        .collect();
    let enabled = !i.is_multiple_of(7);
    unsafe {
        println!("trial {i}");
        let event = Owned(send!(class(c"NSEvent"),c"new"; Id));
        let color = send!(class(c"NSColor"), c"colorWithWhite:alpha:", f64 => 0.8, f64 => 0.5 + f64::from(i%10)/20.; Id);
        tree(feo_hq_label(title, size, weight, color, (i % 2) as i32), 0);
        let fallback = if i.is_multiple_of(5) {
            ns(c"missing fallback")
        } else {
            ns(c"camera")
        };
        tree(feo_hq_glyph(a, fallback, size, color), 0);
        let card = feo_hq_card_view(rect, title, note, labels[0], labels[1], a, b, primary);
        tree(card, 0);
        scrim(card, event.0);
        let items = send!(class(c"NSArray"),c"arrayWithObjects:count:", *const Id => labels.as_ptr(), usize => count; Id);
        let menu = build_menu(rect, title, items, selected, a, enabled);
        tree(menu, 0);
        scrim(menu, event.0);
        clicks(menu, event.0, count, selected, enabled);
        let mut ring = null_mut();
        let hold = feo_hq_hold_view(rect, title, &mut ring);
        assert!(!ring.is_null());
        let pill = children(hold)[0];
        let layers = children(children(pill)[0]);
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[1], ring);
        tree(hold, 0);
        let matrix = send!(ring,c"transform";Transform).0;
        assert!(matrix[0].abs() < 1e-10 && matrix[1] > 0.999 && matrix[4] > 0.999);
        for fill in [0., f64::from(i) / 319., 1., 0.375] {
            feo_hq_hold_set(ring, fill);
            assert_eq!(send!(ring,c"strokeEnd";f64), fill);
            println!("fill {fill:?}");
        }
    }
}
