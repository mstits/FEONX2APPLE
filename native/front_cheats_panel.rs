// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Main-thread utility panel. Never borrow the rows across a host or AppKit
//! call. Ending an edit, changing focus or showing an alert can reenter us.
use super::*;
use layout::{Row, Views};
use std::fmt::Write;

thread_local! {
    static PANEL: OnceCell<Panel> = const { OnceCell::new() };
}

#[derive(Clone, Copy, PartialEq)]
enum Details {
    Message,
    Report,
    Entry(i32),
}

pub(super) struct Panel {
    pub target: Owned,
    pub views: Views,
    rows: RefCell<Rc<[Row]>>,
    signature: RefCell<String>,
    rebuilding: Cell<bool>,
    details: Cell<Details>,
    timer: Cell<Option<Owned>>,
    up_on_deactivate: Cell<bool>,
    pub finding: Cell<bool>,
}

pub(super) fn with(f: impl FnOnce(&Panel)) {
    PANEL.with(|panel| {
        if let Some(p) = panel.get() {
            f(p);
        }
    });
}

pub(super) fn refresh() {
    with(Panel::refresh)
}

pub(super) fn show() {
    PANEL.with(|panel| {
        let p = panel.get_or_init(Panel::new);
        unsafe {
            sync_level(p.views.window.0);
            send!(p.views.window.0, c"orderFront:", Id => p.target.0; ());
        }
        p.refresh();
        p.start_timer();
    });
}

pub(super) unsafe fn sync_level(panel: Id) {
    const FLOATING: isize = 3;
    unsafe {
        let game = send!(win(), c"level"; isize);
        send!(panel, c"setLevel:", isize => (game + 1).max(FLOATING); ());
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_sync_panel_level() {
    with(|p| unsafe { sync_level(p.views.window.0) })
}

fn plain(i: i32) -> bool {
    unsafe { dm_cheat_kind_at(i) == 0 && dm_cheat_flags_at(i) & (PAIR_OFF | ONCE) == 0 }
}

fn matches(i: i32, query: Id) -> bool {
    unsafe {
        if send!(query, c"length"; usize) == 0 {
            return true;
        }
        let contains = |s: String| {
            let range =
                send!(string(&s), c"rangeOfString:options:", Id => query, usize => 1; Range);
            range.location != isize::MAX as usize
        };
        contains(display_name(i)) || contains(engine(dm_cheat_section_at(i)))
    }
}

// Ignore transient state, notes and runtime errors. These can all change
// in place without disturbing scroll position, focus or an active editor.
fn signature(query: Id) -> String {
    unsafe {
        let n = dm_cheats_ncheats();
        let mut sig = format!("{n}/{}/{}/", dm_cheats_found(), text(query));
        for i in 0..n {
            let _ = write!(
                sig,
                "{}:{}|",
                engine(dm_cheat_name_at(i)),
                dm_cheat_flags_at(i)
            );
        }
        for i in 0..dm_cheats_nothers() {
            let _ = write!(
                sig,
                "{}:{}|",
                engine(dm_cheats_other(i)),
                engine(dm_cheats_other_version(i))
            );
        }
        for i in 0..dm_cheats_nskipped() {
            let _ = write!(sig, "{}|", engine(dm_cheats_skipped_name(i)));
        }
        for i in 0..dm_cheats_nsources() {
            let _ = write!(sig, "{}|", engine(dm_cheats_source(i)));
        }
        sig
    }
}

fn header() -> String {
    unsafe {
        let build = current_build();
        if !nonempty(dm_cheats_dir_path()) {
            if nonempty(dm_cheats_build()) {
                return format!("{build} — cheats off (DM_CHEATS or DM_ROOT is not set)");
            }
            return "Cheats are off: no cheats folder (DM_CHEATS or DM_ROOT is not set)".to_owned();
        }
        if dm_cheats_found() == 0 {
            return format!("No cheats for {build}");
        }
        let (mut n, mut on, mut masters) = (0, 0, 0);
        for i in 0..dm_cheats_ncheats() {
            let kind = dm_cheat_kind_at(i);
            if !has_row(i) || kind == 3 {
                continue;
            }
            if kind == 1 {
                masters += 1;
            } else {
                n += 1;
                on += i32::from(kind == 0 && dm_cheat_on_at(i) != 0);
            }
        }
        let mut msg = format!("{build}: {n} cheats, {on} on");
        if masters != 0 {
            let _ = write!(msg, ", {masters} master");
        }
        msg
    }
}

fn editor(field: Id) -> bool {
    unsafe { !send!(field, c"currentEditor"; Id).is_null() }
}

impl Panel {
    fn new() -> Self {
        unsafe {
            let target = Owned(send!(delegate(), c"new"; Id));
            let views = layout::make(target.0);
            Self {
                target,
                views,
                rows: RefCell::new(Rc::from([])),
                signature: RefCell::new(String::new()),
                rebuilding: Cell::new(false),
                details: Cell::new(Details::Message),
                timer: Cell::new(None),
                up_on_deactivate: Cell::new(false),
                finding: Cell::new(false),
            }
        }
    }

    fn rows(&self) -> Rc<[Row]> {
        Rc::clone(&self.rows.borrow())
    }

    fn visible(&self) -> bool {
        unsafe { send!(self.views.window.0, c"isVisible"; bool) }
    }

    pub(super) fn give_key_back(&self) {
        unsafe {
            if !win().is_null() && send!(self.views.window.0, c"isKeyWindow"; bool) {
                send!(win(), c"makeKeyWindow"; ());
            }
        }
    }

    fn abort_edits(&self) {
        for row in self.rows().iter() {
            if editor(row.value.0) {
                unsafe {
                    send!(row.value.0, c"abortEditing"; bool);
                }
            }
        }
    }

    fn fill_header(&self) {
        let v = &self.views;
        unsafe {
            send!(v.header, c"setStringValue:", Id => string(&header()); ());
            send!(v.header, c"setToolTip:", Id => string(&engine(dm_cheats_report())); ());
            let bid = dm_cheats_build();
            send!(v.copy_build, c"setHidden:", bool => !nonempty(bid); ());
            if nonempty(bid) {
                send!(v.copy_build, c"setToolTip:", Id => string(&format!("Copy {}", engine(bid))); ());
            }
            dm_mac_l10n_apply_view(v.header);
            let enabled = dm_cheats_master() != 0;
            send!(v.master, c"setState:", isize => isize::from(enabled); ());
            send!(v.safe, c"setHidden:", bool => dm_cheats_safe() == 0; ());
            let mut some_on = false;
            let mut some_off = false;
            for i in (0..dm_cheats_ncheats()).filter(|&i| plain(i)) {
                if dm_cheat_on_at(i) != 0 {
                    some_on = true;
                } else {
                    some_off = true;
                }
                if some_on && some_off {
                    break;
                }
            }
            send!(v.select_all, c"setEnabled:", bool => enabled && some_off; ());
            send!(v.deselect_all, c"setEnabled:", bool => enabled && some_on; ());
            send!(v.folder, c"setEnabled:", bool => nonempty(dm_cheats_dir_path()); ());
        }
    }

    fn refresh(&self) {
        if !self.visible() || self.rebuilding.get() {
            return;
        }
        self.fill_header();
        let query = unsafe { send!(self.views.search, c"stringValue"; Id) };
        let sig = signature(query);
        if *self.signature.borrow() == sig {
            self.update_rows();
        } else {
            self.rebuild(query);
            self.signature.replace(sig);
        }
    }

    fn rebuild(&self, query: Id) {
        unsafe {
            let clip = send!(self.views.scroll, c"contentView"; Id);
            let y = send!(clip, c"bounds"; Rect).origin.y;
            let stack = self.views.stack;
            self.rebuilding.set(true);
            self.abort_edits();
            let old = Owned(send!(send!(stack, c"arrangedSubviews"; Id), c"copy"; Id));
            for view in elements(old.0) {
                send!(view, c"removeFromSuperview"; ());
            }
            let append = |view: Id| send!(stack, c"addArrangedSubview:", Id => view; ());
            let mut rows = Vec::new();
            let mut section = Vec::new();
            for i in 0..dm_cheats_ncheats() {
                if !has_row(i) || !matches(i, query) {
                    continue;
                }
                if let Some(name) = section_header(&mut section, i) {
                    append(layout::section(&name));
                }
                if dm_cheat_kind_at(i) == 3 {
                    append(layout::note(&display_name(i)));
                } else {
                    let (view, row) = layout::row(self.target.0, i);
                    rows.push(row);
                    append(view);
                }
            }
            for i in 0..dm_cheats_nskipped() {
                let name = engine(dm_cheats_skipped_name(i));
                let reason = engine(dm_cheats_skipped_why(i));
                append(layout::note(&format!(
                    "Left out of this build: {name} — {reason}"
                )));
            }
            for i in 0..dm_cheats_nothers() {
                append(layout::note(&format!(
                    "Cheats for {}: another version of the game, its addresses do not fit this one",
                    other_build(i)
                )));
            }
            if dm_cheats_found() == 0 {
                for i in 0..dm_cheats_nsources() {
                    append(layout::source(self.target.0, i));
                }
            }
            self.rows.replace(rows.into());
            dm_mac_l10n_apply_cheats_rows(stack);
            self.rebuilding.set(false);
            if y > 0. {
                // Defer until Auto Layout has recomputed the document height.
                later(Box::into_raw(Box::new(y)).cast(), restore_scroll);
            }
        }
    }

    fn update_rows(&self) {
        unsafe {
            for row in self.rows().iter() {
                let i = row.index;
                let b = row.check.0;
                let once = !row.label.0.is_null();
                let enabled = dm_cheat_kind_at(i) == 0
                    && (!once || (dm_cheats_master() != 0 && dm_cheat_on_at(i) == 0));
                send!(b, c"setEnabled:", bool => enabled; ());
                let name = title(i);
                let full = dm_mac_l10n_translate_cheat_title(string(&name));
                let old = if once {
                    send!(row.label.0, c"stringValue"; Id)
                } else {
                    send!(b, c"setState:", isize => row_state(i); ());
                    send!(b, c"title"; Id)
                };
                if !send!(old, c"isEqualToString:", Id => full; bool) {
                    let target = if once {
                        send!(row.label.0, c"setStringValue:", Id => full; ());
                        row.label.0
                    } else {
                        send!(b, c"setTitle:", Id => full; ());
                        b
                    };
                    let hint = dm_mac_l10n_translate_cheat_tooltip(tip(i, &name));
                    send!(target, c"setToolTip:", Id => hint; ());
                }
                if !row.value.0.is_null() && !editor(row.value.0) {
                    layout::set_value(row.value.0, i);
                }
            }
        }
    }

    fn set_details(&self, kind: Details, msg: Id) {
        self.details.set(kind);
        unsafe { send!(self.views.details, c"setStringValue:", Id => msg; ()) }
    }

    pub(super) fn message(&self, msg: &str) {
        self.set_details(Details::Message, string(msg));
    }

    pub(super) fn report(&self) {
        self.set_details(
            Details::Report,
            string(&engine(unsafe { dm_cheats_report() })),
        );
    }

    fn info(&self, i: i32) {
        unsafe {
            let value = if (0..dm_cheats_ncheats()).contains(&i) {
                let mut preview = [0; 1024];
                dm_cheat_preview(i, preview.as_mut_ptr(), preview.len());
                preview[1023] = 0;
                let full = format!(
                    "{}\n{}{}",
                    display_name(i),
                    engine(preview.as_ptr()),
                    engine(dm_cheat_note_at(i))
                );
                let spaces =
                    send!(class(c"NSCharacterSet"), c"whitespaceAndNewlineCharacterSet"; Id);
                send!(string(&full), c"stringByTrimmingCharactersInSet:", Id => spaces; Id)
            } else {
                ns(c"")
            };
            self.set_details(Details::Entry(i), value);
        }
    }

    fn refresh_info(&self, i: i32) {
        if self.details.get() == Details::Entry(i) {
            self.info(i);
        }
    }

    fn start_timer(&self) {
        unsafe {
            let old = self.timer.take();
            if let Some(timer) = old
                && send!(timer.0, c"isValid"; bool)
            {
                self.timer.set(Some(timer));
                return;
            }
            let timer = send!(class(c"NSTimer"),
                c"scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:",
                f64 => 1., Id => self.target.0, Id => sel(c"tick"), Id => NIL, bool => true; Id);
            self.timer.set(Some(Owned(objc_retain(timer))));
        }
    }

    fn stop_timer(&self) {
        if let Some(timer) = self.timer.take() {
            unsafe { send!(timer.0, c"invalidate"; ()) }
        }
    }
}

unsafe extern "C" fn restore_scroll(ctx: Id) {
    let y = unsafe { *Box::from_raw(ctx.cast::<f64>()) };
    with(|p| unsafe {
        if !p.visible() {
            return;
        }
        let c = send!(p.views.scroll, c"contentView"; Id);
        let height = send!(p.views.doc, c"frame"; Rect).size.height;
        let max = (height - send!(c, c"bounds"; Rect).size.height).max(0.);
        send!(c, c"setBoundsOrigin:", Point => Point { x: 0., y: y.min(max) }; ());
    });
}

unsafe extern "C" fn copy_id(_: Id, _: Id, _: Id) {
    if copy_build_id() {
        with(|p| {
            p.message(&format!(
                "Copied build ID: {}",
                engine(unsafe { dm_cheats_build() })
            ))
        });
    }
}

unsafe extern "C" fn report(_: Id, _: Id, _: Id) {
    with(Panel::report)
}

unsafe extern "C" fn select(_: Id, cmd: Id, _: Id) {
    let selected = cmd == sel(c"selectAllCheats:");
    unsafe {
        for i in 0..dm_cheats_ncheats() {
            if plain(i) && (dm_cheat_on_at(i) != 0) != selected {
                dm_cheat_toggle(i);
            }
        }
    }
    refresh();
}

unsafe extern "C" fn click(_: Id, _: Id, button: Id) {
    unsafe {
        let i = send!(button, c"tag"; isize) as i32;
        if (0..dm_cheats_ncheats()).contains(&i) {
            // A second Apply must leave an already pending request alone.
            if dm_cheat_flags_at(i) & ONCE != 0 && dm_cheat_on_at(i) != 0 {
                return;
            }
            dm_cheat_toggle(i);
        }
        with(|p| p.refresh_info(i));
        refresh();
    }
}

unsafe extern "C" fn info(_: Id, _: Id, button: Id) {
    with(|p| p.info(unsafe { send!(button, c"tag"; isize) as i32 }));
}

unsafe extern "C" fn end_editing(_: Id, _: Id, notification: Id) {
    with(|p| unsafe {
        let field = send!(notification, c"object"; Id);
        let info = send!(notification, c"userInfo"; Id);
        let movement = send!(info, c"objectForKeyedSubscript:", Id => ns(c"NSTextMovement"); Id);
        let how = send!(movement, c"integerValue"; isize);
        if field != p.views.search && !p.rebuilding.get() {
            let tag = send!(field, c"tag"; isize);
            let i = tag as i32;
            if p.rows()
                .iter()
                .any(|r| r.index as isize == tag && r.value.0 == field)
            {
                let input = send!(field, c"stringValue"; Id);
                if dm_cheat_value_set(i, send!(input, c"UTF8String"; Text)) != 0 {
                    NSBeep();
                    layout::set_value(field, i);
                }
                p.refresh_info(i);
            }
        }
        if matches!(how, 0x10 | 0x17) {
            // Return or Cancel
            p.give_key_back();
        }
    });
}

unsafe extern "C" fn changed(_: Id, _: Id, notification: Id) {
    with(|p| {
        if unsafe { send!(notification, c"object"; Id) } == p.views.search {
            p.refresh();
        }
    });
}

unsafe extern "C" fn give_back(_: Id) {
    with(Panel::give_key_back)
}

unsafe extern "C" fn command(_: Id, _: Id, field: Id, _: Id, selector: Id) -> bool {
    if selector != sel(c"cancelOperation:") {
        return false;
    }
    let mut handled = false;
    with(|p| unsafe {
        if field == p.views.search {
            later(NIL, give_back);
        } else {
            send!(field, c"abortEditing"; bool);
            layout::set_value(field, send!(field, c"tag"; isize) as i32);
            p.give_key_back();
            handled = true;
        }
    });
    handled
}

unsafe extern "C" fn check_key(_: Id) {
    with(|p| {
        if !editor(p.views.search) && !p.rows().iter().any(|r| editor(r.value.0)) {
            p.give_key_back();
        }
    });
}

unsafe extern "C" fn became_key(_: Id, _: Id, _: Id) {
    unsafe { later(NIL, check_key) }
}

unsafe extern "C" fn tick(_: Id, _: Id) {
    with(|p| {
        if !p.visible() {
            p.stop_timer();
            return;
        }
        p.refresh();
        if let Details::Entry(i) = p.details.get() {
            p.info(i);
        }
    });
}

unsafe extern "C" fn resigned(_: Id, _: Id, _: Id) {
    with(|p| {
        p.up_on_deactivate.set(p.visible());
        p.stop_timer();
    });
}

unsafe extern "C" fn rearm(_: Id) {
    with(|p| {
        if p.up_on_deactivate.get() {
            p.start_timer();
        }
    });
}

unsafe extern "C" fn active(_: Id, _: Id, _: Id) {
    unsafe { later(NIL, rearm) }
}

unsafe extern "C" fn close(_: Id, _: Id, window: Id) -> bool {
    let mut close = true;
    with(|p| unsafe {
        if window == p.views.window.0 {
            p.stop_timer();
            p.abort_edits();
            p.give_key_back();
            send!(window, c"orderOut:", Id => NIL; ());
            close = false;
        }
    });
    close
}

unsafe extern "C" fn yes(_: Id, _: Id) -> bool {
    true
}

fn delegate() -> Id {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| unsafe {
        register(
            c"NSPanel",
            c"DmCheatsNSPanel",
            &[],
            &[(c"canBecomeKeyWindow", yes as Imp, c"B@:")],
        );
        register(
            c"NSView",
            c"DmCheatsDocView",
            &[],
            &[(c"isFlipped", yes as Imp, c"B@:")],
        );
        register(
            c"NSView",
            c"DmCheatsDropView",
            &[],
            &[
                (c"draggingEntered:", files::entered as Imp, c"Q@:@"),
                (c"performDragOperation:", files::dropped as Imp, c"B@:@"),
            ],
        );
        register(
            c"NSObject",
            c"DmCheatsPanel",
            &[
                c"NSWindowDelegate",
                c"NSTextFieldDelegate",
                c"NSSearchFieldDelegate",
            ],
            &[
                (c"windowDidBecomeKey:", became_key as Imp, c"v@:@"),
                (c"windowShouldClose:", close as Imp, c"B@:@"),
                (c"appResignedActive:", resigned as Imp, c"v@:@"),
                (c"appBecameActive:", active as Imp, c"v@:@"),
                (c"tick", tick as Imp, c"v@:"),
                (c"copyBuildID:", copy_id as Imp, c"v@:@"),
                (c"openFolder:", open_folder as Imp, c"v@:@"),
                (c"reload:", reload as Imp, c"v@:@"),
                (c"toggleMaster:", master as Imp, c"v@:@"),
                (c"restoreSafe:", restore as Imp, c"v@:@"),
                (c"showReport:", report as Imp, c"v@:@"),
                (c"selectAllCheats:", select as Imp, c"v@:@"),
                (c"deselectAllCheats:", select as Imp, c"v@:@"),
                (c"cheatClicked:", click as Imp, c"v@:@"),
                (c"infoClicked:", info as Imp, c"v@:@"),
                (c"controlTextDidEndEditing:", end_editing as Imp, c"v@:@"),
                (c"controlTextDidChange:", changed as Imp, c"v@:@"),
                (
                    c"control:textView:doCommandBySelector:",
                    command as Imp,
                    c"B@:@@:",
                ),
                (c"findCheats:", files::find as Imp, c"v@:@"),
                (c"importFound:", files::import_found as Imp, c"v@:@"),
                (c"copyCompile:", files::copy_command as Imp, c"v@:@"),
            ],
        ) as usize
    }) as Id
}
