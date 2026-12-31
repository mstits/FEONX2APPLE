// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Offline HTML applet. One session owns the front-end page. Only the
//! asynchronous form exposes an SDK event, including when no viewer exists.
use crate::force::{Entry, service};
use std::{
    collections::VecDeque,
    env,
    ffi::{OsStr, c_char, c_void},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    ptr,
    sync::{Condvar, Mutex, MutexGuard, TryLockError},
};

type Ptr = *mut c_void;
type Text = *const c_char;
const OK: u32 = 0;
const FAIL: u32 = 0x2a2;
const ARG_SIZE: usize = 0x2000;
const URL_SIZE: usize = 0x1000;
const MESSAGES: usize = 32;

#[repr(C)]
struct Options {
    delay: u32,
    pulse: u32,
}

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn dm_input_hold(hold: i32);
    fn dm_thread_native_wait(entering: i32);
    fn hle_bind_system_event(event: Ptr, autoclear: i32);
    fn hle_clear_system_event(event: Ptr);
    fn hle_signal_system_event(event: Ptr);
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn front_web_open(
        dir: Text,
        path: Text,
        callback: Text,
        hidden: i32,
        opts: *const Options,
    ) -> i32;
    fn front_web_show();
    fn front_web_send(msg: Text, n: usize);
    fn front_web_close();
    fn strnlen(text: Text, max: usize) -> usize;
}

// The guest need not initialize unused argument or string padding. Read
// individual lengths and values, including unaligned entries, via raw pointers.
struct Arguments {
    path: [u8; 0xc00],
    callback: [u8; 0x400],
    hidden: bool,
    options: Options,
}

unsafe fn copy_string(dst: &mut [u8], src: Text, limit: usize) -> usize {
    let n = if src.is_null() {
        0
    } else {
        unsafe { strnlen(src, limit.min(dst.len() - 1)) }
    };
    if n > 0 {
        unsafe { ptr::copy_nonoverlapping(src.cast(), dst.as_mut_ptr(), n) };
    }
    dst[n] = 0;
    n
}

impl Arguments {
    // The SDK passes an argument block of ARG_SIZE bytes. The first
    // instance of each field wins, even if too short for a numeric value.
    unsafe fn read(arg: *const u8, sync: bool) -> Self {
        let mut args = Self {
            path: [0; 0xc00],
            callback: [0; 0x400],
            hidden: false,
            options: Options { delay: 0, pulse: 0 },
        };
        if arg.is_null() {
            return args;
        }
        let mut seen = 0;
        let mut offset = 8usize;
        let count = unsafe { arg.cast::<u16>().read_unaligned() };
        for _ in 0..count {
            if offset + 8 > ARG_SIZE {
                break;
            }
            let key = unsafe { arg.add(offset).cast::<u16>().read_unaligned() };
            let len = unsafe { arg.add(offset + 2).cast::<u16>().read_unaligned() } as usize;
            offset += 8;
            if offset + len > ARG_SIZE {
                break;
            }
            let p = unsafe { arg.add(offset) };
            offset += len;
            let bit = match key {
                3 => 1,
                6 => 2,
                0x1c => 4,
                0x1d => 8,
                0x41 => 16,
                _ => continue,
            };
            if seen & bit != 0 {
                continue;
            }
            seen |= bit;
            if key == 3 || key == 6 {
                let dst = if key == 3 {
                    &mut args.callback[..]
                } else {
                    &mut args.path[..]
                };
                unsafe { copy_string(dst, p.cast(), len) };
            } else if len >= 4 {
                let number = unsafe { p.cast::<u32>().read_unaligned() };
                match key {
                    0x1c => args.options.delay = number,
                    0x1d => args.options.pulse = number,
                    _ => args.hidden = !sync && number == 1,
                }
            }
            if seen == 31 {
                break;
            }
        }
        args
    }
}

fn root() -> Vec<u8> {
    let mut dir = if let Some(html) = env::var_os("DM_HTML") {
        html.into_vec()
    } else if let Some(rom) = env::var_os("DM_ROMFS") {
        let mut dir = rom.into_vec();
        while dir.len() > 1 && dir.last() == Some(&b'/') {
            dir.pop();
        }
        dir.truncate(dir.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1));
        dir.extend_from_slice(b"html");
        dir
    } else if let Some(root) = env::var_os("DM_ROOT") {
        let mut dir = root.into_vec();
        dir.extend_from_slice(b"/html");
        dir
    } else {
        let mut dir = env::var_os("HOME").unwrap_or_default().into_vec();
        dir.extend_from_slice(b"/dm-work/html");
        dir
    };
    dir.truncate(1023);
    dir
}

// Strip query and fragment only for the file probe. Preserve the full path
// and callback when opening the viewer. Use the pinned search and size limits.
fn document(path: &[u8]) -> Option<Vec<u8>> {
    let file = path[..1023]
        .split(|b| matches!(b, 0 | b'?' | b'#'))
        .next()?;
    if file.is_empty() || file[0] == b'/' || file.windows(2).any(|pair| pair == b"..") {
        return None;
    }
    let mut dir = root();
    let start = dir.len();
    for i in -2..16 {
        dir.truncate(start);
        match i {
            -2 => dir.extend_from_slice(b"/html-document"),
            -1 => {}
            _ => dir.extend_from_slice(format!("/html{i}/html-document").as_bytes()),
        }
        let len = dir.len();
        dir.push(b'/');
        dir.extend_from_slice(file);
        if Path::new(OsStr::from_bytes(&dir)).is_file() {
            dir.truncate(len.min(1023));
            dir.push(0);
            return Some(dir);
        }
    }
    None
}

#[repr(C, align(16))]
struct Event([u8; 0x100]);
fn event() -> Ptr {
    // The SDK owns the bytes. Never borrow them across an event operation.
    static mut EVENT: Event = Event([0; 0x100]);
    (&raw mut EVENT).cast()
}

#[derive(PartialEq, Eq)]
enum Phase {
    Idle,
    Started,
    Shown,
    Ended,
}

struct Page {
    phase: Phase,
    asynchronous: bool,
    real: bool,
    held: bool,
    reason: u32,
    url: [u8; URL_SIZE],
    url_len: usize,
    messages: VecDeque<Vec<u8>>,
    // Logging limits are process-wide, independent of session resets.
    log_open: u8,
    log_message: u8,
    log_show: u8,
    log_close: u8,
}

static PAGE: Mutex<Page> = Mutex::new(Page {
    phase: Phase::Idle,
    asynchronous: false,
    real: false,
    held: false,
    reason: 0,
    url: [0; URL_SIZE],
    url_len: 0,
    messages: VecDeque::new(),
    log_open: 8,
    log_message: 16,
    log_show: 8,
    log_close: 8,
});
static ENDED: Condvar = Condvar::new();

fn page() -> MutexGuard<'static, Page> {
    PAGE.lock().unwrap_or_else(|error| error.into_inner())
}

// Recheck after locking. A WebKit callback can enter before a replacement
// starts and then block on PAGE while that replacement is queued.
fn report_page() -> Option<MutexGuard<'static, Page>> {
    let guard = page();
    #[cfg(feo_host_msl)]
    if crate::web_apple::superseded() {
        return None;
    }
    Some(guard)
}

impl Page {
    fn active(&self) -> bool {
        matches!(self.phase, Phase::Started | Phase::Shown)
    }

    fn push(&mut self, message: Vec<u8>) {
        if self.messages.len() == MESSAGES {
            unsafe {
                dm_log(c"[dm] [RED] web: %d content messages from the page not taken by the game; the oldest is dropped".as_ptr(), MESSAGES as i32)
            };
            self.messages.pop_front();
        }
        self.messages.push_back(message);
    }

    fn release(&mut self) {
        if self.held {
            self.held = false;
            unsafe { dm_input_hold(0) };
        }
    }

    fn show(&mut self) {
        self.phase = Phase::Shown;
        self.held = true;
        unsafe { dm_input_hold(1) };
    }

    unsafe fn end(&mut self, reason: u32, url: Text) {
        if !self.active() {
            return;
        }
        self.reason = reason;
        self.url_len = unsafe { copy_string(&mut self.url, url, URL_SIZE) };
        self.phase = Phase::Ended;
        self.release();
        if self.asynchronous {
            unsafe { hle_signal_system_event(event()) };
        }
        ENDED.notify_all();
    }

    // Exit reason, a NUL-terminated URL field, then the size including its
    // terminator (zero for an empty URL). Leave guest padding untouched.
    unsafe fn finish(&mut self, result: Ptr) {
        if !result.is_null() {
            let size = if self.url_len == 0 {
                0
            } else {
                self.url_len + 1
            };
            unsafe {
                result.cast::<u64>().write_unaligned(self.reason.into());
                ptr::copy_nonoverlapping(
                    self.url.as_ptr(),
                    result.cast::<u8>().add(8),
                    self.url_len + 1,
                );
                result
                    .cast::<u8>()
                    .add(8 + URL_SIZE)
                    .cast::<u64>()
                    .write_unaligned(size as u64);
            }
        }
        if self.real {
            unsafe { front_web_close() };
        }
        self.messages.clear();
        self.phase = Phase::Idle;
        self.real = false;
        if self.asynchronous {
            unsafe { hle_clear_system_event(event()) };
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_web_message(msg: Text, n: usize) {
    if msg.is_null() && n != 0 || n > isize::MAX as usize {
        return;
    }
    let Some(mut page) = report_page() else {
        return;
    };
    if page.log_message > 0 {
        page.log_message -= 1;
        let text = if msg.is_null() { c"".as_ptr() } else { msg };
        unsafe {
            dm_log(
                c"[dm] web: content message from the page: \"%.*s\"".as_ptr(),
                n.min(80) as i32,
                text,
            )
        };
    }
    if page.active() {
        let message = if n == 0 {
            Vec::new()
        } else {
            unsafe { core::slice::from_raw_parts(msg.cast::<u8>(), n) }.to_vec()
        };
        page.push(message);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_web_ended(reason: u32, url: Text) {
    let Some(mut page) = report_page() else {
        return;
    };
    unsafe { end_page(&mut page, reason, url) }
}

// Guest requests act on the locked session regardless of which view is
// still visible while the main queue drains.
unsafe fn end_page(page: &mut Page, reason: u32, url: Text) {
    if page.active() {
        let text = if url.is_null() || unsafe { *url == 0 } {
            c"(none)".as_ptr()
        } else {
            url
        };
        unsafe {
            dm_log(
                c"[dm] web: the page ended: exit reason %u, last URL %s".as_ptr(),
                reason,
                text,
            );
            page.end(reason, url);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_web_failed(why: Text) {
    let Some(mut page) = report_page() else {
        return;
    };
    if page.real && page.active() {
        let why = if why.is_null() { c"?".as_ptr() } else { why };
        unsafe {
            dm_log(
                c"[dm] [RED] web: the page could not be shown (%s); the stand-in answers".as_ptr(),
                why,
            )
        };
        page.real = false;
        unsafe { front_web_close() };
        if page.phase == Phase::Started {
            page.push(Vec::new());
        } else {
            unsafe { page.end(0, ptr::null()) };
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_web_wake_teardown() {
    // Pair with the predicate under the same lock to avoid a lost wakeup.
    let _page = page();
    ENDED.notify_all();
}

fn wait_end() {
    let mut page = page();
    while page.active() && unsafe { dm_teardown_is_parking() == 0 } {
        page = ENDED.wait(page).unwrap_or_else(|error| error.into_inner());
    }
    drop(page);
    // This can terminate the current guest thread.
    if unsafe { dm_teardown_is_parking() != 0 } {
        unsafe { dm_teardown_check_current_thread() };
    }
}

unsafe fn open(arg: *const u8, sync: bool) {
    let args = unsafe { Arguments::read(arg, sync) };
    let path = args.path.as_ptr().cast::<c_char>();
    let callback = if args.callback[0] == 0 {
        c"http://localhost/".as_ptr()
    } else {
        args.callback.as_ptr().cast()
    };
    let mut page = page();
    if page.phase != Phase::Idle {
        unsafe { front_web_close() };
        page.release();
    }
    page.asynchronous = !sync;
    page.messages.clear();
    page.held = false;
    page.reason = 0;
    page.url[0] = 0;
    page.url_len = 0;
    page.phase = Phase::Started;
    // The front end copies these arguments and queues the UI on the main
    // thread. Serialize requests and reports in the order they arrive.
    let dir = document(&args.path);
    page.real = dir.as_ref().is_some_and(|dir| unsafe {
        front_web_open(
            dir.as_ptr().cast(),
            path,
            callback,
            args.hidden.into(),
            &args.options,
        ) == 0
    });
    if page.log_open > 0 {
        page.log_open -= 1;
        if let Some(dir) = &dir
            && page.real
        {
            let mode = if args.hidden {
                c"hidden until it appears"
            } else {
                c"shown"
            };
            unsafe {
                dm_log(
                    c"[dm] web: offline page %s from %s (%s, callback URL %s)".as_ptr(),
                    path,
                    dir.as_ptr().cast::<c_char>(),
                    mode.as_ptr(),
                    callback,
                )
            };
        } else {
            let why = if dir.is_some() {
                c"no web view (windowless)"
            } else {
                c"not found (DM_HTML)"
            };
            unsafe {
                dm_log(c"[dm] web: offline page %s: %s; the stand-in answers (it loads at once and closes when it appears)".as_ptr(), path, why.as_ptr())
            };
        }
    }
    if !page.real {
        page.push(Vec::new());
    } else if !args.hidden {
        page.show();
    }
}

extern "C" fn session(_: Ptr) {}
extern "C" fn work_size() -> usize {
    0xd0
}
extern "C" fn initialize(_: Ptr, _: Ptr, _: usize) {}
extern "C" fn finalize(_: Ptr) {
    let mut page = page();
    if page.active() {
        unsafe {
            end_page(&mut page, 2, ptr::null());
            page.finish(ptr::null_mut())
        };
    }
}

unsafe extern "C" fn start(_: Ptr, out: *mut Ptr, arg: *const u8) -> u32 {
    // The SDK constructs the shared event between the host's lookup and
    // insertion. Keep simultaneous starts in order without holding PAGE
    // across guest code. A contending guest must yield its core, as with
    // dm_host_lock, so the constructor can finish a priority handoff.
    static START: Mutex<()> = Mutex::new(());
    let _guard = match START.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            unsafe { dm_thread_native_wait(1) };
            let guard = START.lock().unwrap_or_else(|e| e.into_inner());
            unsafe { dm_thread_native_wait(0) };
            guard
        }
    };
    unsafe {
        hle_bind_system_event(event(), 0);
        hle_clear_system_event(event());
        if !out.is_null() {
            out.write_unaligned(event());
        }
        open(arg, false);
    }
    OK
}

extern "C" fn appear(_: Ptr) -> u32 {
    let mut page = page();
    if page.phase == Phase::Started && page.real {
        if page.log_show > 0 {
            page.log_show -= 1;
            unsafe {
                dm_log(
                    c"[dm] web::OfflineWebSession::Appear: the page is shown and holds the input"
                        .as_ptr(),
                )
            };
        }
        page.show();
        unsafe { front_web_show() };
    } else if page.active() {
        if page.log_close > 0 {
            page.log_close -= 1;
            unsafe {
                dm_log(c"[dm] web::OfflineWebSession::Appear: the stand-in closes at once (no page shown)".as_ptr())
            };
        }
        unsafe { page.end(0, ptr::null()) };
    }
    1
}

unsafe extern "C" fn send(_: Ptr, msg: Text, n: usize) -> u32 {
    let page = page();
    if page.real && page.active() {
        let len = if msg.is_null() {
            0
        } else {
            unsafe { strnlen(msg, n) }
        };
        unsafe { front_web_send(msg, len) };
    }
    1
}

unsafe extern "C" fn receive(_: Ptr, out: *mut usize, buf: *mut c_char, n: usize) -> u32 {
    let mut page = page();
    let Some(message) = page.messages.pop_front() else {
        return 0;
    };
    let len = message.len().min(n.saturating_sub(1));
    if !buf.is_null() && n > 0 {
        unsafe {
            ptr::copy_nonoverlapping(message.as_ptr(), buf.cast(), len);
            buf.add(len).write(0);
        }
    }
    if !out.is_null() {
        unsafe { out.write_unaligned(len) };
    }
    1
}

extern "C" fn needs_wait(_: *const c_void) -> u32 {
    (page().phase != Phase::Idle).into()
}

extern "C" fn request_exit(_: Ptr) {
    unsafe {
        dm_log(c"[dm] web::OfflineWebSession::RequestExit".as_ptr());
        end_page(&mut page(), 2, ptr::null());
    }
}

unsafe extern "C" fn wait(_: Ptr, result: Ptr) -> u32 {
    wait_end();
    unsafe { page().finish(result) };
    OK
}

unsafe fn synchronous(result: Ptr, arg: *const u8, name: Text) -> u32 {
    unsafe { open(arg, true) };
    if !page().real {
        unsafe {
            page().finish(ptr::null_mut());
            dm_log(c"[dm] web::%s: no page shown (cut)".as_ptr(), name)
        };
        return FAIL;
    }
    unsafe { wait(ptr::null_mut(), result) }
}

unsafe extern "C" fn offline(result: Ptr, arg: *const u8) -> u32 {
    unsafe { synchronous(result, arg, c"ShowOfflineHtmlPage".as_ptr()) }
}
unsafe extern "C" fn offline_gen0(result: Ptr, arg: *const u8) -> u32 {
    unsafe { synchronous(result, arg, c"ShowOfflineHtmlPageGen0".as_ptr()) }
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_web_services: [Entry; 14] = [
    service!(c"_ZN2nn3web17OfflineWebSessionC1Ev", c"offline HTML session (host web view, no applet): nothing to construct", session(Ptr)),
    service!(c"_ZN2nn3web17OfflineWebSessionD1Ev", c"offline HTML session (host web view)", session(Ptr)),
    service!(c"_ZN2nn3web17OfflineWebSession17GetWorkBufferSizeEv", c"offline HTML session work buffer: the SDK's size (0xd0), unused by the host", work_size()->usize),
    service!(c"_ZN2nn3web17OfflineWebSession10InitializeEPvm", c"offline HTML session (host web view): the work buffer is not used", initialize(Ptr,Ptr,usize)),
    service!(c"_ZN2nn3web17OfflineWebSession8FinalizeEv", c"offline HTML session: a page still open is closed", finalize(Ptr)),
    service!(c"_ZN2nn3web17OfflineWebSession5StartEPPNS_2os15SystemEventTypeERKNS0_22ShowOfflineHtmlPageArgE", c"start an offline HTML page in the host's web view (the stand-in without the page)", start(Ptr,*mut Ptr,*const u8)->u32),
    service!(c"_ZN2nn3web17OfflineWebSession6AppearEv", c"show the offline HTML page (the stand-in closes at once)", appear(Ptr)->u32),
    service!(c"_ZN2nn3web17OfflineWebSession21TrySendContentMessageEPKcm", c"content message to the offline HTML page", send(Ptr,Text,usize)->u32),
    service!(c"_ZN2nn3web17OfflineWebSession24TryReceiveContentMessageEPmPcm", c"content message from the offline HTML page, oldest first (size without the terminating zero)", receive(Ptr,*mut usize,*mut c_char,usize)->u32),
    service!(c"_ZNK2nn3web17OfflineWebSession16NeedsWaitForExitEv", c"whether the offline HTML page was started and not waited for", needs_wait(*const c_void)->u32),
    service!(c"_ZN2nn3web17OfflineWebSession11RequestExitEv", c"close the offline HTML page at the game's request (exit reason 2; the exit event fires)", request_exit(Ptr)),
    service!(c"_ZN2nn3web17OfflineWebSession11WaitForExitEPNS0_26OfflineHtmlPageReturnValueE", c"wait for the offline HTML page's end: its exit reason and last URL", wait(Ptr,Ptr)->u32),
    service!(c"_ZN2nn3web19ShowOfflineHtmlPageEPNS0_26OfflineHtmlPageReturnValueERKNS0_22ShowOfflineHtmlPageArgE", c"offline HTML page in the host's web view, waited for (fails without the page)", offline(Ptr,*const u8)->u32),
    service!(c"_ZN2nn3web23ShowOfflineHtmlPageGen0EPNS0_26OfflineHtmlPageReturnValueERKNS0_22ShowOfflineHtmlPageArgE", c"Switch 1 / Gen0 offline HTML page in the host's web view, waited for (fails without the page)", offline_gen0(Ptr,*const u8)->u32),
];
