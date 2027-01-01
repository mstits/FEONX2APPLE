// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Build the fixed AppKit hierarchy once. The panel owns its content view,
//! the stack views retain their arranged subviews, including hidden rows.
use super::*;

pub(super) struct Views {
    pub window: Owned,
    pub header: Id,
    pub copy_build: Id,
    pub safe: Id,
    pub master: Id,
    pub select_all: Id,
    pub deselect_all: Id,
    pub search: Id,
    pub scroll: Id,
    pub stack: Id,
    pub doc: Id,
    pub details: Id,
    pub folder: Id,
}

const TRUNCATE_TAIL: usize = 4;
const LEADING: isize = 5;
const SMALL: usize = 1;
const TOP: &CStr = c"topAnchor";
const LEFT: &CStr = c"leadingAnchor";
const RIGHT: &CStr = c"trailingAnchor";
const BOTTOM: &CStr = c"bottomAnchor";
const WIDTH: &CStr = c"widthAnchor";

unsafe fn button(target: Id, label: &CStr, action: &CStr) -> Id {
    unsafe {
        send!(class(c"NSButton"), c"buttonWithTitle:target:action:",
            Id => ns(label), Id => target, Id => sel(action); Id)
    }
}

unsafe fn checkbox(target: Id, label: Id, action: &CStr) -> Id {
    unsafe {
        send!(class(c"NSButton"), c"checkboxWithTitle:target:action:",
            Id => label, Id => target, Id => sel(action); Id)
    }
}

unsafe fn layout(view: Id) {
    unsafe { send!(view, c"setTranslatesAutoresizingMaskIntoConstraints:", bool => false; ()) }
}

unsafe fn stack(views: &[Id], vertical: bool, spacing: f64) -> Id {
    unsafe {
        let s = send!(class(c"NSStackView"), c"stackViewWithViews:", Id => array(views); Id);
        send!(s, c"setOrientation:", isize => isize::from(vertical); ());
        if vertical {
            send!(s, c"setAlignment:", isize => LEADING; ());
        }
        send!(s, c"setSpacing:", f64 => spacing; ());
        layout(s);
        s
    }
}

unsafe fn horizontal(views: &[Id]) -> Id {
    unsafe { stack(views, false, 8.) }
}

unsafe fn compress(view: Id) {
    unsafe {
        send!(view, c"setContentCompressionResistancePriority:forOrientation:",
            f32 => 250., isize => 0; ());
    }
}

unsafe fn hug(view: Id, priority: f32) {
    unsafe {
        send!(view, c"setContentHuggingPriority:forOrientation:",
            f32 => priority, isize => 0; ());
    }
}

fn label(value: Id) -> Id {
    unsafe { send!(class(c"NSTextField"), c"labelWithString:", Id => value; Id) }
}

pub(super) fn note(value: &str) -> Id {
    unsafe {
        let value = string(value);
        let l = label(value);
        let color = send!(class(c"NSColor"), c"secondaryLabelColor"; Id);
        send!(l, c"setTextColor:", Id => color; ());
        send!(l, c"setLineBreakMode:", usize => TRUNCATE_TAIL; ());
        send!(l, c"setToolTip:", Id => value; ());
        compress(l);
        l
    }
}

fn view(name: &CStr, rect: Rect) -> Id {
    unsafe {
        let raw = send!(class(name), c"alloc"; Id);
        objc_autorelease(send!(raw, c"initWithFrame:", Rect => rect; Id))
    }
}

unsafe fn anchor(view: Id, edge: &CStr) -> Id {
    unsafe {
        let get: unsafe extern "C" fn(Id, Id) -> Id =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        get(view, sel(edge))
    }
}

unsafe fn pin(a: Id, edge: &CStr, b: Id, other: &CStr, offset: f64) -> Id {
    unsafe {
        send!(anchor(a, edge), c"constraintEqualToAnchor:constant:", Id => anchor(b,other),
            f64 => offset; Id)
    }
}

unsafe fn activate(constraints: &[Id]) {
    unsafe {
        send!(class(c"NSLayoutConstraint"), c"activateConstraints:", Id => array(constraints); ());
    }
}

#[repr(C)]
struct Insets {
    top: f64,
    left: f64,
    bottom: f64,
    right: f64,
}

unsafe fn document() -> (Id, Id, Id) {
    unsafe {
        let scroll = view(c"NSScrollView", Rect::default());
        send!(scroll, c"setHasVerticalScroller:", bool => true; ());
        send!(scroll, c"setAutohidesScrollers:", bool => true; ());
        layout(scroll);
        let doc = view(c"DmCheatsDocView", Rect::default());
        layout(doc);
        send!(scroll, c"setDocumentView:", Id => doc; ());
        let rows = view(c"NSStackView", Rect::default());
        send!(rows, c"setOrientation:", isize => 1; ());
        send!(rows, c"setAlignment:", isize => LEADING; ());
        send!(rows, c"setSpacing:", f64 => 4.; ());
        let insets = Insets {
            top: 8.,
            left: 8.,
            bottom: 8.,
            right: 8.,
        };
        send!(rows, c"setEdgeInsets:", Insets => insets; ());
        layout(rows);
        send!(doc, c"addSubview:", Id => rows; ());
        // The document tracks the width of its clip view. Only the height
        // follows content so horizontal scrolling is never necessary.
        let clip = send!(scroll, c"contentView"; Id);
        activate(&[
            pin(rows, TOP, doc, TOP, 0.),
            pin(rows, LEFT, doc, LEFT, 0.),
            pin(rows, RIGHT, doc, RIGHT, 0.),
            pin(doc, LEFT, clip, LEFT, 0.),
            pin(doc, WIDTH, clip, WIDTH, 0.),
            pin(doc, TOP, clip, TOP, 0.),
            pin(doc, BOTTOM, rows, BOTTOM, 0.),
        ]);
        (scroll, doc, rows)
    }
}

unsafe fn window(target: Id) -> (Owned, Id) {
    const STYLE: usize = 1 | 2 | 8 | 16; // titled, closable, resizable, utility
    const PANEL: Rect = Rect {
        origin: Point { x: 0., y: 0. },
        size: Size {
            width: 480.,
            height: 560.,
        },
    };
    unsafe {
        let raw = send!(class(c"DmCheatsNSPanel"), c"alloc"; Id);
        let owner = Owned(send!(raw, c"initWithContentRect:styleMask:backing:defer:",
            Rect => PANEL, usize => STYLE, usize => 2, bool => false; Id));
        let panel = owner.0;
        send!(panel, c"setTitle:", Id => ns(c"Cheats"); ());
        send!(panel, c"setReleasedWhenClosed:", bool => false; ());
        send!(panel, c"setFloatingPanel:", bool => true; ());
        panel::sync_level(panel);
        send!(panel, c"setBecomesKeyOnlyIfNeeded:", bool => true; ());
        send!(panel, c"setCollectionBehavior:", usize => 1 << 8; ());
        send!(panel, c"setFrameAutosaveName:", Id => ns(c"DmCheatsPanel"); bool);
        send!(panel, c"setMinSize:", Size => Size { width: 360., height: 260. }; ());
        send!(panel, c"setDelegate:", Id => target; ());
        let nc = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        for (name, action) in [
            (
                NSApplicationDidResignActiveNotification,
                c"appResignedActive:",
            ),
            (
                NSApplicationDidBecomeActiveNotification,
                c"appBecameActive:",
            ),
        ] {
            send!(nc, c"addObserver:selector:name:object:", Id => target, Id => sel(action),
                Id => name, Id => app(); ());
        }
        let content = view(c"DmCheatsDropView", PANEL);
        send!(content, c"registerForDraggedTypes:", Id => array(&[NSPasteboardTypeFileURL]); ());
        send!(panel, c"setContentView:", Id => content; ());
        (owner, content)
    }
}

pub(super) unsafe fn make(target: Id) -> Views {
    unsafe {
        let (window, content) = window(target);
        let header = label(ns(c""));
        layout(header);
        send!(header, c"setLineBreakMode:", usize => TRUNCATE_TAIL; ());
        compress(header);
        hug(header, 250.);
        let copy_build = button(target, c"Copy Build ID", c"copyBuildID:");
        send!(copy_build, c"setControlSize:", usize => SMALL; ());
        hug(copy_build, 1000.);
        let head = horizontal(&[header, copy_build]);
        let warning = note("Last run ended unexpectedly with cheats on: all are off.");
        let orange = send!(class(c"NSColor"), c"systemOrangeColor"; Id);
        send!(warning, c"setTextColor:", Id => orange; ());
        let safe = horizontal(&[warning, button(target, c"Restore", c"restoreSafe:")]);
        let master = checkbox(target, ns(c"Cheats On"), c"toggleMaster:");
        let select_all = button(target, c"Select All", c"selectAllCheats:");
        let deselect_all = button(target, c"Deselect All", c"deselectAllCheats:");
        let search = objc_autorelease(send!(class(c"NSSearchField"), c"new"; Id));
        send!(search, c"setPlaceholderString:", Id => ns(c"Search"); ());
        send!(search, c"setDelegate:", Id => target; ());
        send!(search, c"setSendsSearchStringImmediately:", bool => true; ());
        hug(search, 250.);
        let tools = horizontal(&[master, select_all, deselect_all, search]);
        let (scroll, doc, rows) = document();
        let details = send!(class(c"NSTextField"), c"wrappingLabelWithString:", Id => ns(c""); Id);
        layout(details);
        send!(details, c"setSelectable:", bool => false; ());
        let font = class(c"NSFont");
        let size = send!(font, c"smallSystemFontSize"; f64);
        let mono = send!(font, c"monospacedSystemFontOfSize:weight:",
            f64 => size, f64 => NSFontWeightRegular; Id);
        send!(details, c"setFont:", Id => mono; ());
        send!(details, c"setMaximumNumberOfLines:", isize => 8; ());
        compress(details);
        let folder = button(target, c"Open Folder", c"openFolder:");
        let bottom = horizontal(&[
            button(target, c"Reload", c"reload:"),
            folder,
            button(target, c"Find Cheats…", c"findCheats:"),
            button(target, c"Report", c"showReport:"),
        ]);
        let top = stack(&[head, safe, tools], true, 6.);
        for v in [top, scroll, details, bottom] {
            send!(content, c"addSubview:", Id => v; ());
        }
        activate(&[
            pin(top, TOP, content, TOP, 10.),
            pin(top, LEFT, content, LEFT, 8.),
            pin(top, RIGHT, content, RIGHT, -8.),
            pin(head, RIGHT, top, RIGHT, 0.),
            pin(tools, RIGHT, top, RIGHT, 0.),
            pin(scroll, TOP, top, BOTTOM, 8.),
            pin(scroll, LEFT, content, LEFT, 0.),
            pin(scroll, RIGHT, content, RIGHT, 0.),
            pin(scroll, BOTTOM, details, TOP, -6.),
            pin(details, LEFT, content, LEFT, 8.),
            pin(details, RIGHT, content, RIGHT, -8.),
            pin(details, BOTTOM, bottom, TOP, -6.),
            pin(bottom, LEFT, content, LEFT, 8.),
            send!(anchor(bottom, RIGHT), c"constraintLessThanOrEqualToAnchor:constant:",
                Id => anchor(content, RIGHT), f64 => -8.; Id),
            pin(bottom, BOTTOM, content, BOTTOM, -8.),
        ]);
        if !send!(window.0, c"setFrameUsingName:", Id => ns(c"DmCheatsPanel"); bool)
            && !win().is_null()
        {
            let game = send!(win(), c"frame"; Rect);
            let height = send!(window.0, c"frame"; Rect).size.height;
            let point = Point {
                x: game.origin.x + game.size.width + 8.,
                y: game.origin.y + game.size.height - height,
            };
            send!(window.0, c"setFrameOrigin:", Point => point; ());
        }
        dm_mac_l10n_apply_window(window.0);
        Views {
            window,
            header,
            copy_build,
            safe,
            master,
            select_all,
            deselect_all,
            search,
            scroll,
            stack: rows,
            doc,
            details,
            folder,
        }
    }
}

pub(super) fn section(value: &str) -> Id {
    unsafe {
        let l = label(string(value));
        let font = class(c"NSFont");
        let size = send!(font, c"systemFontSize"; f64);
        let bold = send!(font, c"boldSystemFontOfSize:", f64 => size; Id);
        send!(l, c"setFont:", Id => bold; ());
        l
    }
}

pub(super) unsafe fn source(target: Id, i: i32) -> Id {
    unsafe {
        let copy = button(target, c"Copy Command", c"copyCompile:");
        send!(copy, c"setTag:", isize => i as isize; ());
        send!(copy, c"setControlSize:", usize => SMALL; ());
        let source = engine(dm_cheats_source(i));
        horizontal(&[
            note(&format!(
                "{source}: anchored cheats, not compiled for this build yet"
            )),
            copy,
        ])
    }
}

// Retain each control independently so an AppKit notification during a
// rebuild never leaves callbacks holding a dangling field or checkbox.
pub(super) struct Row {
    pub index: i32,
    pub check: Owned,
    pub value: Owned,
    pub label: Owned,
}

pub(super) unsafe fn set_value(field: Id, i: i32) {
    unsafe {
        let mut cur = [0u8; 64];
        if dm_cheat_value_get(i, cur.as_mut_ptr().cast(), cur.len()) != 0
            && let Ok(cur) = CStr::from_bytes_until_nul(&cur)
        {
            let cur = ns(cur);
            let old = send!(field, c"stringValue"; Id);
            if !send!(old, c"isEqualToString:", Id => cur; bool) {
                send!(field, c"setStringValue:", Id => cur; ());
            }
        }
    }
}

unsafe fn value_field(target: Id, i: i32) -> Id {
    unsafe {
        let field = send!(class(c"NSTextField"), c"textFieldWithString:", Id => ns(c""); Id);
        set_value(field, i);
        let bounds = engine(dm_cheat_value_bounds(i));
        send!(field, c"setPlaceholderString:", Id => string(&bounds); ());
        let tip = format!("Value ({}, {bounds})", engine(dm_cheat_type_at(i)));
        send!(field, c"setToolTip:", Id => string(&tip); ());
        send!(field, c"setTag:", isize => i as isize; ());
        send!(field, c"setDelegate:", Id => target; ());
        send!(field, c"setControlSize:", usize => SMALL; ());
        let constraint = send!(anchor(field, WIDTH), c"constraintEqualToConstant:", f64 => 90.; Id);
        send!(constraint, c"setActive:", bool => true; ());
        field
    }
}

pub(super) unsafe fn row(target: Id, i: i32) -> (Id, Row) {
    unsafe {
        let flags = dm_cheat_flags_at(i);
        let once = flags & ONCE != 0;
        let name = title(i);
        let tip = tip(i, &name);
        let name = string(&name);
        let mut views = Vec::with_capacity(4);
        let mut label_view = NIL;
        let mut value = NIL;
        let check = if once {
            label_view = label(name);
            send!(label_view, c"setLineBreakMode:", usize => TRUNCATE_TAIL; ());
            send!(label_view, c"setToolTip:", Id => tip; ());
            compress(label_view);
            views.push(label_view);
            let b = button(target, c"Apply", c"cheatClicked:");
            send!(b, c"setControlSize:", usize => SMALL; ());
            b
        } else {
            let b = checkbox(target, name, c"cheatClicked:");
            send!(send!(b, c"cell"; Id), c"setLineBreakMode:", usize => TRUNCATE_TAIL; ());
            compress(b);
            send!(b, c"setState:", isize => row_state(i); ());
            views.push(b);
            b
        };
        send!(check, c"setTag:", isize => i as isize; ());
        send!(check, c"setEnabled:", bool => dm_cheat_kind_at(i) == 0; ());
        send!(check, c"setToolTip:", Id => tip; ());
        if flags & ASK != 0 {
            value = value_field(target, i);
            views.push(value);
        }
        if once {
            views.push(check);
        }
        let icon = send!(class(c"NSImage"), c"imageWithSystemSymbolName:accessibilityDescription:",
            Id => ns(c"info.circle"), Id => ns(c"Details"); Id);
        let info = if icon.is_null() {
            button(target, c"i", c"infoClicked:")
        } else {
            send!(class(c"NSButton"), c"buttonWithImage:target:action:", Id => icon,
                Id => target, Id => sel(c"infoClicked:"); Id)
        };
        send!(info, c"setBordered:", bool => false; ());
        send!(info, c"setTag:", isize => i as isize; ());
        send!(info, c"setToolTip:", Id => ns(c"Show what it writes now, and its note"); ());
        views.push(info);
        (
            horizontal(&views),
            Row {
                index: i,
                check: Owned(objc_retain(check)),
                value: Owned(objc_retain(value)),
                label: Owned(objc_retain(label_view)),
            },
        )
    }
}
