// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Panel drag and drop, asynchronous discovery, and user-confirmed file import.
//! Keep file identity, replacement and backup semantics with NSFileManager.
use super::*;
use panel::Panel;
use std::collections::HashSet;

fn title_id() -> String {
    format!("{:016X}", unsafe { (*dm_game_cur()).program_id })
}

unsafe fn read_drop(info: Id) -> Id {
    unsafe {
        let board = send!(info, c"draggingPasteboard"; Id);
        let yes = send!(class(c"NSNumber"), c"numberWithBool:", bool => true; Id);
        let options = send!(class(c"NSDictionary"), c"dictionaryWithObject:forKey:", Id => yes,
            Id => NSPasteboardURLReadingFileURLsOnlyKey; Id);
        send!(board, c"readObjectsForClasses:options:", Id => array(&[class(c"NSURL")]), Id => options; Id)
    }
}

pub(super) unsafe extern "C" fn entered(_: Id, _: Id, info: Id) -> usize {
    unsafe {
        usize::from(elements(read_drop(info)).any(|url| {
            let name = text(send!(url, c"lastPathComponent"; Id)).to_ascii_lowercase();
            name.ends_with(".txt") || name.ends_with(".cheats.toml")
        }))
    }
}

unsafe extern "C" fn import_drop(ctx: Id) {
    let urls = Owned(ctx);
    panel::with(|p| unsafe { import(p, urls.0) });
}

pub(super) unsafe extern "C" fn dropped(_: Id, _: Id, info: Id) -> bool {
    unsafe {
        let urls = read_drop(info);
        if send!(urls, c"count"; usize) == 0 {
            return false;
        }
        // The modal questions must not hold Finder's drag session open.
        let mut accepted = false;
        panel::with(|_| {
            later(objc_retain(urls), import_drop);
            accepted = true;
        });
        accepted
    }
}

unsafe fn resource(url: Id, key: Id) -> Id {
    unsafe {
        let mut value = NIL;
        send!(url, c"getResourceValue:forKey:error:", *mut Id => &mut value, Id => key,
            *mut Id => null_mut(); bool);
        value
    }
}

unsafe fn contents(manager: Id, path: Id) -> impl Iterator<Item = Id> {
    unsafe {
        elements(
            send!(manager, c"contentsOfDirectoryAtPath:error:", Id => path,
            *mut Id => null_mut(); Id),
        )
    }
}

unsafe fn append(path: Id, component: Id) -> Id {
    unsafe { send!(path, c"stringByAppendingPathComponent:", Id => component; Id) }
}

unsafe fn url(path: Id) -> Id {
    unsafe { send!(class(c"NSURL"), c"fileURLWithPath:", Id => path; Id) }
}

// Match only 16 hexadecimal digits followed by .txt, preserving directory
// enumeration order within each of the two groups.
fn build_file(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 20
        && b[..16].iter().all(u8::is_ascii_hexdigit)
        && b[16..].eq_ignore_ascii_case(b".txt")
}

unsafe fn discover(build: Id, tid: &str) -> Id {
    const SKIP_HIDDEN_VOLUMES: usize = 2;
    unsafe {
        let fm = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        let base = text(append(
            NSHomeDirectory(),
            ns(c"Library/Application Support"),
        ));
        let mut dirs = Vec::new();
        for t in [&tid.to_ascii_lowercase(), tid] {
            let mods = format!("{base}/Ryujinx/mods/contents/{t}");
            dirs.push(format!("{mods}/cheats"));
            for sub in contents(fm, string(&mods)) {
                dirs.push(format!("{mods}/{}/cheats", text(sub)));
            }
        }
        for name in ["yuzu", "citron", "eden", "sudachi", "suyu"] {
            let load = format!("{base}/{name}/load/{tid}");
            for sub in contents(fm, string(&load)) {
                dirs.push(format!("{load}/{}/cheats", text(sub)));
            }
        }
        let keys = array(&[NSURLVolumeIsLocalKey]);
        let volumes = send!(fm, c"mountedVolumeURLsIncludingResourceValuesForKeys:options:",
            Id => keys, usize => SKIP_HIDDEN_VOLUMES; Id);
        for volume in elements(volumes) {
            let local = resource(volume, NSURLVolumeIsLocalKey);
            let root = send!(volume, c"path"; Id);
            if send!(local, c"boolValue"; bool) && !root.is_null() {
                dirs.push(format!("{}/atmosphere/contents/{tid}/cheats", text(root)));
            }
        }
        let mut seen = HashSet::new();
        let mut mine = Vec::new();
        let mut other = Vec::new();
        for dir in dirs {
            let dir = string(&dir);
            let real = send!(dir, c"stringByResolvingSymlinksInPath"; Id);
            if !seen.insert(text(send!(real, c"lowercaseString"; Id))) {
                continue;
            }
            for file in contents(fm, dir) {
                if !build_file(&text(file)) {
                    continue;
                }
                let file_url = url(append(dir, file));
                if send!(send!(file, c"uppercaseString"; Id), c"hasPrefix:", Id => build; bool) {
                    mine.push(file_url);
                } else {
                    other.push(file_url);
                }
            }
        }
        mine.extend(other);
        array(&mine)
    }
}

// Dispatch owns the request until the main-queue completion. The worker
// touches only immutable Foundation inputs. All AppKit references, including
// the retained button and its original title, are released on the main queue.
struct Search {
    button: Owned,
    title: Owned,
    build: Owned,
    tid: String,
    found: Owned,
}

pub(super) unsafe extern "C" fn find(_: Id, _: Id, button: Id) {
    panel::with(|p| unsafe {
        if p.finding.replace(true) {
            return;
        }
        let title = Owned(objc_retain(send!(button, c"title"; Id)));
        send!(button, c"setTitle:", Id => ns(c"Looking…"); ());
        send!(button, c"setEnabled:", bool => false; ());
        dm_mac_l10n_apply_view(button);
        let search = Box::new(Search {
            button: Owned(objc_retain(button)),
            title,
            build: Owned(objc_retain(string(&engine(dm_cheats_build())))),
            tid: title_id(),
            found: Owned(NIL),
        });
        dispatch_async_f(
            dispatch_get_global_queue(0x19, 0),
            Box::into_raw(search).cast(),
            scan,
        );
    });
}

unsafe extern "C" fn scan(ctx: Id) {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let search = &mut *ctx.cast::<Search>();
        search.found = Owned(objc_retain(discover(search.build.0, &search.tid)));
        objc_autoreleasePoolPop(pool);
        later(ctx, finish);
    }
}

unsafe extern "C" fn finish(ctx: Id) {
    let result = unsafe { Box::from_raw(ctx.cast::<Search>()) };
    panel::with(|p| unsafe {
        p.finding.set(false);
        let button = result.button.0;
        send!(button, c"setTitle:", Id => result.title.0; ());
        send!(button, c"setEnabled:", bool => true; ());
        let window = send!(button, c"window"; Id);
        if !send!(window, c"isVisible"; bool) {
            return;
        }
        let menu = Owned(send!(class(c"NSMenu"), c"new"; Id));
        if send!(result.found.0, c"count"; usize) == 0 {
            disabled(
                menu.0,
                "No cheat files of this game in Ryujinx, the yuzu family or an SD card",
            );
        }
        for file in elements(result.found.0) {
            let dir = send!(file, c"URLByDeletingLastPathComponent"; Id);
            let path = send!(dir, c"path"; Id);
            let parent = text(send!(path, c"stringByAbbreviatingWithTildeInPath"; Id));
            let name = text(send!(file, c"lastPathComponent"; Id));
            let title = string(&format!("{name} — {parent}"));
            let item = add(menu.0, title, p.target.0, Some(c"importFound:"), c"");
            send!(item, c"setRepresentedObject:", Id => file; ());
        }
        dm_mac_l10n_apply(menu.0);
        let y = send!(button, c"bounds"; Rect).size.height;
        send!(menu.0, c"popUpMenuPositioningItem:atLocation:inView:", Id => NIL,
            Point => Point { x: 0., y }, Id => button; bool);
    });
}

pub(super) unsafe extern "C" fn import_found(_: Id, _: Id, item: Id) {
    panel::with(|p| unsafe {
        let file = send!(item, c"representedObject"; Id);
        if !file.is_null() {
            import(p, array(&[file]));
        }
    });
}

fn ask(p: &Panel, message: &str, info: &str, yes: &CStr) -> bool {
    unsafe {
        let alert = Owned(send!(class(c"NSAlert"), c"new"; Id));
        send!(alert.0, c"setMessageText:", Id => string(message); ());
        send!(alert.0, c"setInformativeText:", Id => string(info); ());
        for title in [yes, c"Cancel"] {
            send!(alert.0, c"addButtonWithTitle:", Id => ns(title); Id);
        }
        dm_mac_l10n_apply_alert(alert.0);
        let result = modal_alert_run(alert.0, p.views.window.0);
        p.give_key_back();
        result == 1000
    }
}

fn destination(p: &Panel, name: Id, tid: &str, build: &str) -> Option<Id> {
    let file = text(name);
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".cheats.toml") {
        return Some(name);
    }
    if !lower.ends_with(".txt") {
        return None;
    }
    unsafe {
        if send!(name, c"length"; usize) >= 16 {
            let prefix = send!(name, c"substringToIndex:", usize => 16; Id);
            let id = text(send!(prefix, c"uppercaseString"; Id));
            if id != tid && id.len() == 16 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Some(string(&format!("{id}.txt")));
            }
        }
    }
    let message = format!("Is “{file}” for this version of the game?");
    let info = format!(
        "Its name does not say which build it is for. It will be used as the cheats of {}.",
        current_build()
    );
    ask(p, &message, &info, c"Use for This Build").then(|| string(&format!("{build}.txt")))
}

unsafe fn resolve(url: Id) -> Id {
    unsafe {
        let real = send!(url, c"URLByResolvingSymlinksInPath"; Id);
        if real.is_null() { url } else { real }
    }
}

unsafe fn same_file(source: Id, destination: Id) -> bool {
    unsafe {
        let from = resource(source, NSURLFileResourceIdentifierKey);
        let to = resource(destination, NSURLFileResourceIdentifierKey);
        if !from.is_null() && !to.is_null() {
            send!(from, c"isEqual:", Id => to; bool)
        } else {
            let a = send!(source, c"URLByStandardizingPath"; Id);
            let b = send!(destination, c"URLByStandardizingPath"; Id);
            send!(a, c"isEqual:", Id => b; bool)
        }
    }
}

unsafe fn copy_file(p: &Panel, fm: Id, dir: Id, file: Id, dest: Id) -> bool {
    const REPLACEMENT_DIR: usize = 99;
    const USER_DOMAIN: usize = 1;
    const KEEP_BACKUP: usize = 2;
    unsafe {
        let path = append(dir, dest);
        let destination = url(path);
        let source = resolve(file);
        let exists = send!(fm, c"fileExistsAtPath:", Id => path; bool);
        if exists {
            if same_file(source, resolve(destination)) {
                return false;
            }
            let name = text(dest);
            let info =
                format!("The current one is kept as {name}.bak (an older {name}.bak is replaced).");
            if !ask(p, &format!("Replace {name}?"), &info, c"Replace") {
                return false;
            }
        }

        // Always stage on the destination volume. A failed copy must leave
        // any existing file intact. Remove the staging directory on all exits.
        let mut error = NIL;
        let folder =
            send!(class(c"NSURL"), c"fileURLWithPath:isDirectory:", Id => dir, bool => true; Id);
        let stage = send!(fm, c"URLForDirectory:inDomain:appropriateForURL:create:error:",
            usize => REPLACEMENT_DIR, usize => USER_DOMAIN, Id => folder, bool => true, *mut Id => &mut error; Id);
        let path = || send!(send!(file, c"path"; Id), c"UTF8String"; Text);
        let reason = |e| send!(send!(e, c"localizedDescription"; Id), c"UTF8String"; Text);
        if stage.is_null() {
            dm_log(
                c"[dm] [RED] cheats: cannot create staging folder for %s: %s".as_ptr(),
                path(),
                reason(error),
            );
            return false;
        }
        let staged = send!(stage, c"URLByAppendingPathComponent:", Id => dest; Id);
        let mut ok = false;
        if !staged.is_null()
            && send!(fm, c"copyItemAtURL:toURL:error:", Id => source,
            Id => staged, *mut Id => &mut error; bool)
        {
            ok = if exists {
                let backup = send!(dest, c"stringByAppendingString:", Id => ns(c".bak"); Id);
                send!(fm, c"replaceItemAtURL:withItemAtURL:backupItemName:options:resultingItemURL:error:",
                    Id => destination, Id => staged, Id => backup, usize => KEEP_BACKUP,
                    *mut Id => null_mut(), *mut Id => &mut error; bool)
            } else {
                send!(fm, c"moveItemAtURL:toURL:error:", Id => staged, Id => destination,
                    *mut Id => &mut error; bool)
            };
        }
        send!(fm, c"removeItemAtURL:error:", Id => stage, *mut Id => null_mut(); bool);
        if staged.is_null() {
            dm_log(
                c"[dm] [RED] cheats: cannot stage %s into the cheats folder".as_ptr(),
                path(),
            );
        } else if !ok {
            dm_log(
                c"[dm] [RED] cheats: cannot copy %s into the cheats folder: %s".as_ptr(),
                path(),
                reason(error),
            );
        }
        ok
    }
}

unsafe fn import(p: &Panel, urls: Id) {
    unsafe {
        let dir = dm_cheats_dir_path();
        let build = dm_cheats_build();
        if !nonempty(dir) || !nonempty(build) || CStr::from_ptr(build).to_bytes().len() != 16 {
            NSBeep();
            return;
        }
        let dir = string(&engine(dir));
        let build = engine(build);
        let tid = title_id();
        let fm = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        send!(fm, c"createDirectoryAtPath:withIntermediateDirectories:attributes:error:",
            Id => dir, bool => true, Id => NIL, *mut Id => null_mut(); bool);
        let mut any = false;
        for file in elements(urls) {
            let name = send!(file, c"lastPathComponent"; Id);
            if let Some(dest) = destination(p, name, &tid, &build) {
                any |= copy_file(p, fm, dir, file, dest);
            }
        }
        if any {
            dm_cheats_reload();
            panel::refresh();
            p.report();
        }
    }
}

fn quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

// Preserve the panel's existing clipboard text. This action never invokes
// a shell or runs a compiler.
pub(super) unsafe extern "C" fn copy_command(_: Id, _: Id, button: Id) {
    panel::with(|p| unsafe {
        let i = send!(button, c"tag"; isize) as i32;
        let dir = engine(dm_cheats_dir_path());
        let file = text(append(string(&dir), string(&engine(dm_cheats_source(i)))));
        let build = engine(dm_cheats_build());
        let cmd = format!(
            "python3 scripts/cheat_anchor.py compile {} --nso '<the ExeFS/main of build {build}>' -o {}",
            quote(&file),
            quote(&dir)
        );
        paste(string(&cmd));
        p.message(&format!("Copied (run it in the nxnative folder): {cmd}"));
        dm_mac_l10n_apply_view(p.views.details);
    });
}
