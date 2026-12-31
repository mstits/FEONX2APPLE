// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Offline HTML applet on macOS. Guest calls copy their arguments before
//! dispatch. All AppKit and WebKit objects stay on the main thread.
//! The installer extracts only the JavaScript literal from pinned web_apple.m.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char, c_void},
    ptr::{self, null, null_mut},
    rc::Rc,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

type Text = *const c_char;
const NIL: Id = null_mut();
const SHIM: &str = env!("FEO_WEB_SHIM");
const UTF8: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Options {
    delay: u32,
    pulse: u32,
}
type Point = [f64; 2];
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    origin: Point,
    size: Point,
}

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn dm_audio_muted() -> i32;
    fn dm_input_peek(buttons: *mut u64, axes: *mut i32);
    fn dm_web_message(msg: Text, len: usize);
    fn dm_web_ended(reason: u32, url: Text);
    fn dm_web_failed(reason: Text);
    fn front_metal_layer() -> Id;
    fn front_web_attach(view: Id);
    fn front_web_detach(view: Id);
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;

    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: Id, context: Id, func: unsafe extern "C" fn(Id));
    static _NSConcreteStackBlock: [Id; 32];
    static NSRunLoopCommonModes: Id;
    static NSURLErrorDomain: Id;
    // Keep a hard dependency on WebKit even when linking with dead stripping.
    #[link_name = "OBJC_CLASS_$_WKWebView"]
    static WEB_VIEW: u8;
    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn objc_getProtocol(name: Text) -> Id;
    fn class_addProtocol(class: Id, proto: Id) -> bool;
    fn class_addMethod(class: Id, selector: Id, imp: *const c_void, types: Text) -> bool;
    fn class_getMethodImplementation(class: Id, selector: Id) -> *const c_void;
    fn objc_retain(value: Id) -> Id;
    fn objc_release(value: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

// Use +1 for every object stored across a run loop turn. Helpers returning
// unowned strings borrow from the surrounding autorelease pool.
fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}
fn ns(s: &CStr) -> Id {
    unsafe { string(s) }
}
fn from_bytes(b: &[u8]) -> Owned {
    unsafe {
        let obj = send!(class(c"NSString"), c"alloc"; Id);
        let s = send!(obj, c"initWithBytes:length:encoding:", *const u8 => b.as_ptr(), usize => b.len(), usize => UTF8; Id);
        Owned(if s.is_null() { objc_retain(ns(c"")) } else { s })
    }
}
unsafe fn utf8(obj: Id) -> Text {
    unsafe { send!(obj, c"UTF8String"; Text) }
}
fn enabled(key: &CStr) -> bool {
    unsafe {
        let value = getenv(key.as_ptr());
        !value.is_null() && atoi(value) != 0
    }
}

// The active page owns a view subclass and a separate delegate. The delegate
// has no strong back reference. A callback for a retired page can never reach
// its replacement. Clone the Rc before messaging Cocoa, which may reenter.
thread_local! {
    static CURRENT: RefCell<Option<Rc<Page>>> = const { RefCell::new(None) };
    static LOGS: Cell<usize> = const { Cell::new(0) };
    static FALLBACKS: Cell<usize> = const { Cell::new(0) };
}
static TOUCH: AtomicBool = AtomicBool::new(false);

// The guest issues open and close while holding its session lock. Invalidate
// the old view immediately, even when the main queue has yet to drain.
static GENERATION: AtomicU64 = AtomicU64::new(0);

struct Page {
    generation: u64,
    view: Owned,
    web: Owned,
    delegate: Owned,
    dir: Owned,
    top: Owned,
    callback: Owned,
    timer: Cell<Option<Owned>>,
    pending: RefCell<Vec<Owned>>,
    shown: Cell<bool>,
    loaded: Cell<bool>,
    closed: Cell<bool>,
    mask: Cell<u64>,
    last: Cell<(u64, [i32; 4])>,
}
fn current() -> Option<Rc<Page>> {
    CURRENT.with_borrow(Clone::clone)
}
// Main-thread reports belong to the page whose delegate is executing.
pub(crate) fn superseded() -> bool {
    CURRENT.with_borrow(|page| {
        page.as_ref()
            .is_some_and(|p| p.generation != GENERATION.load(Ordering::Relaxed))
    })
}
fn active(delegate: Id) -> Option<Rc<Page>> {
    current().filter(|p| p.delegate.0 == delegate && !superseded())
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Pair(f64, f64);

unsafe extern "C" fn resized(view: Id, sel: Id, old: Pair) {
    unsafe {
        let base: unsafe extern "C" fn(Id, Id, Pair) =
            std::mem::transmute(class_getMethodImplementation(class(c"NSView"), sel));
        base(view, sel, old);
        if let Some(page) = current().filter(|p| p.view.0 == view) {
            page.place();
        }
    }
}
unsafe extern "C" fn hit_test(view: Id, sel: Id, at: Pair) -> Id {
    if !current().is_some_and(|p| p.view.0 == view && p.shown.get()) {
        return NIL;
    }
    unsafe {
        let base: unsafe extern "C" fn(Id, Id, Pair) -> Id =
            std::mem::transmute(class_getMethodImplementation(class(c"NSView"), sel));
        base(view, sel, at)
    }
}

fn web_classes() -> (Id, Id) {
    // Called on the main queue only. Class encodings describe arm64 macOS.
    unsafe {
        let view = class(c"FeoOfflineView");
        if !view.is_null() {
            return (view, class(c"FeoOfflineDelegate"));
        }
        let view = objc_allocateClassPair(class(c"NSView"), c"FeoOfflineView".as_ptr(), 0);
        let delegate =
            objc_allocateClassPair(class(c"NSObject"), c"FeoOfflineDelegate".as_ptr(), 0);
        for name in [
            c"WKNavigationDelegate",
            c"WKScriptMessageHandler",
            c"WKURLSchemeHandler",
        ] {
            let proto = objc_getProtocol(name.as_ptr());
            if !proto.is_null() {
                class_addProtocol(delegate, proto);
            }
        }
        let add = |cls: Id, name: &CStr, imp: *const c_void, types: &CStr| {
            assert!(class_addMethod(
                cls,
                sel_registerName(name.as_ptr()),
                imp,
                types.as_ptr()
            ));
        };
        add(
            view,
            c"resizeSubviewsWithOldSize:",
            resized as _,
            c"v@:{CGSize=dd}",
        );
        add(view, c"hitTest:", hit_test as _, c"@@:{CGPoint=dd}");
        add(
            delegate,
            c"webView:startURLSchemeTask:",
            serve as _,
            c"v@:@@",
        );
        add(delegate, c"webView:stopURLSchemeTask:", stop as _, c"v@:@@");
        add(
            delegate,
            c"userContentController:didReceiveScriptMessage:",
            script as _,
            c"v@:@@",
        );
        add(
            delegate,
            c"webView:decidePolicyForNavigationAction:decisionHandler:",
            policy as _,
            c"v@:@@@?",
        );
        add(
            delegate,
            c"webView:didFinishNavigation:",
            finished as _,
            c"v@:@@",
        );
        add(
            delegate,
            c"webView:didFailProvisionalNavigation:withError:",
            failed as _,
            c"v@:@@@",
        );
        add(
            delegate,
            c"webView:didFailNavigation:withError:",
            failed as _,
            c"v@:@@@",
        );
        add(
            delegate,
            c"webViewWebContentProcessDidTerminate:",
            terminated as _,
            c"v@:@",
        );
        add(delegate, c"poll:", poll as _, c"v@:@");
        objc_registerClassPair(delegate);
        objc_registerClassPair(view);
        (view, delegate)
    }
}

impl Page {
    fn open(
        generation: u64,
        dir: Owned,
        path: Owned,
        callback: Owned,
        hidden: bool,
        opts: Options,
    ) {
        close();
        unsafe {
            let (view_class, delegate_class) = web_classes();
            let view = Owned(
                send!(send!(view_class, c"alloc"; Id), c"initWithFrame:", Rect => Rect::default(); Id),
            );
            let delegate = Owned(send!(delegate_class, c"new"; Id));
            let config = Owned(send!(class(c"WKWebViewConfiguration"), c"new"; Id));
            send!(config.0, c"setURLSchemeHandler:forURLScheme:", Id => delegate.0, Id => ns(c"dmweb"); ());
            send!(config.0, c"setMediaTypesRequiringUserActionForPlayback:", usize => 0; ());
            let muted = !enabled(c"DM_AUDIO") || dm_audio_muted() != 0;
            let debug = enabled(c"DM_WEB_LOG");
            let source = format!(
                "window.__dm_cfg={{muted:{muted},repeat_delay:{},repeat_pulse:{},debug:{debug}}};{SHIM}",
                opts.delay, opts.pulse
            );
            let js = Owned(
                send!(send!(class(c"WKUserScript"), c"alloc"; Id), c"initWithSource:injectionTime:forMainFrameOnly:", Id => from_bytes(source.as_bytes()).0, isize => 0, bool => false; Id),
            );
            let controller = send!(config.0, c"userContentController"; Id);
            send!(controller, c"addUserScript:", Id => js.0; ());
            send!(controller, c"addScriptMessageHandler:name:", Id => delegate.0, Id => ns(c"dm"); ());
            let wk = ptr::addr_of!(WEB_VIEW).cast_mut().cast();
            let frame = Rect {
                origin: [0.; 2],
                size: [1280., 720.],
            };
            let web = Owned(
                send!(send!(wk, c"alloc"; Id), c"initWithFrame:configuration:", Rect => frame, Id => config.0; Id),
            );
            send!(web.0, c"setNavigationDelegate:", Id => delegate.0; ());
            let no = send!(class(c"NSNumber"), c"numberWithBool:", bool => false; Id);
            send!(web.0, c"setValue:forKey:", Id => no, Id => ns(c"drawsBackground"); ());
            send!(view.0, c"setAutoresizingMask:", usize => 2 | 16; ());
            send!(view.0, c"addSubview:", Id => web.0; ());
            send!(view.0, c"setAlphaValue:", f64 => 0.; ());
            let parts = send!(path.0, c"componentsSeparatedByString:", Id => ns(c"/"); Id);
            let top = if send!(parts, c"count"; usize) > 1 {
                Owned(objc_retain(send!(parts, c"firstObject"; Id)))
            } else {
                Owned(NIL)
            };
            let page = Rc::new(Page {
                generation,
                view,
                web,
                delegate,
                dir,
                top,
                callback,
                timer: Cell::default(),
                pending: RefCell::default(),
                shown: Cell::default(),
                loaded: Cell::default(),
                closed: Cell::default(),
                mask: Cell::default(),
                last: Cell::default(),
            });
            CURRENT.set(Some(page.clone()));
            front_web_attach(page.view.0);
            page.place();
            let keep = Owned(
                send!(send!(class(c"NSCharacterSet"), c"URLFragmentAllowedCharacterSet"; Id), c"mutableCopy"; Id),
            );
            send!(keep.0, c"addCharactersInString:", Id => ns(c"#"); ());
            let q = send!(path.0, c"stringByAddingPercentEncodingWithAllowedCharacters:", Id => keep.0; Id);
            let address = send!(ns(c"dmweb://doc/"), c"stringByAppendingString:", Id => if q.is_null() { ns(c"") } else { q }; Id);
            let url = send!(class(c"NSURL"), c"URLWithString:", Id => address; Id);
            let request = send!(class(c"NSURLRequest"), c"requestWithURL:", Id => url; Id);
            send!(page.web.0, c"loadRequest:", Id => request; Id);
            if !hidden {
                page.show(false);
            }
        }
    }

    fn place(&self) {
        unsafe {
            let [width, height] = send!(self.view.0, c"bounds"; Rect).size;
            if width < 1. || height < 1. {
                return;
            }
            let (w, h) = if width / height > 16. / 9. {
                (height * 16. / 9., height)
            } else {
                (width, width * 9. / 16.)
            };
            let frame = Rect {
                origin: [((width - w) / 2.).floor(), ((height - h) / 2.).floor()],
                size: [w, h],
            };
            send!(self.web.0, c"setFrame:", Rect => frame; ());
            send!(self.web.0, c"setPageZoom:", f64 => w / 1280.; ());
        }
    }

    fn evaluate(&self, source: Id) {
        unsafe {
            send!(self.web.0, c"evaluateJavaScript:completionHandler:", Id => source, Id => NIL; ())
        }
    }

    fn show(&self, focus: bool) {
        if self.closed.get() || self.shown.replace(true) {
            return;
        }
        TOUCH.store(true, Ordering::SeqCst);
        unsafe {
            send!(self.view.0, c"setAlphaValue:", f64 => 1.; ());
            if focus {
                let window = send!(self.view.0, c"window"; Id);
                send!(window, c"makeFirstResponder:", Id => self.web.0; bool);
            }
            let mut b = 0;
            dm_input_peek(&mut b, [0; 4].as_mut_ptr());
            self.mask.set(b);
            self.last.set((0, [0; 4]));
            self.evaluate(ns(c"window.__dm&&__dm.show()"));
            let timer = send!(class(c"NSTimer"), c"timerWithTimeInterval:target:selector:userInfo:repeats:",
                f64 => 1./60., Id => self.delegate.0, Id => sel_registerName(c"poll:".as_ptr()), Id => NIL, bool => true; Id);
            self.timer.set(Some(Owned(objc_retain(timer))));
            let run = send!(class(c"NSRunLoop"), c"mainRunLoop"; Id);
            send!(run, c"addTimer:forMode:", Id => timer, Id => NSRunLoopCommonModes; ());
        }
    }

    fn stop_input(&self) {
        if let Some(timer) = self.timer.take() {
            unsafe { send!(timer.0, c"invalidate"; ()) }
        }
    }

    fn end(&self, reason: u32, url: Text) {
        if self.closed.replace(true) {
            return;
        }
        self.stop_input();
        unsafe { send!(self.view.0, c"setAlphaValue:", f64 => 0.; ()) }
        self.shown.set(false);
        TOUCH.store(false, Ordering::SeqCst);
        unsafe { dm_web_ended(reason, url) }
    }

    fn deliver(&self, msg: Id) {
        // Let Foundation escape the string, including embedded NULs. Remove
        // the array brackets to match the JavaScript string literal upstream.
        unsafe {
            let values = send!(class(c"NSArray"), c"arrayWithObject:", Id => msg; Id);
            let data = send!(class(c"NSJSONSerialization"), c"dataWithJSONObject:options:error:", Id => values, usize => 0, Id => NIL; Id);
            let n = send!(data, c"length"; usize);
            let bytes = send!(data, c"bytes"; *const u8);
            let value = if n >= 2 {
                std::slice::from_raw_parts(bytes.add(1), n - 2)
            } else {
                b"\"\""
            };
            let source = [b"window.__dm&&__dm.recv(".as_slice(), value, b")"].concat();
            self.evaluate(from_bytes(&source).0);
        }
    }
}

fn close() {
    if let Some(page) = CURRENT.take() {
        page.closed.set(true);
        page.stop_input();
        page.shown.set(false);
        TOUCH.store(false, Ordering::SeqCst);
        unsafe {
            let config = send!(page.web.0, c"configuration"; Id);
            let uc = send!(config, c"userContentController"; Id);
            send!(uc, c"removeScriptMessageHandlerForName:", Id => ns(c"dm"); ());
            send!(page.web.0, c"stopLoading"; ());
            send!(page.web.0, c"setNavigationDelegate:", Id => NIL; ());
            front_web_detach(page.view.0);
            send!(page.view.0, c"removeFromSuperview"; ());
        }
    }
}

unsafe extern "C" fn poll(delegate: Id, _: Id, _: Id) {
    let Some(page) = active(delegate) else { return };
    let (mut b, mut axes) = (0, [0i32; 4]);
    unsafe { dm_input_peek(&mut b, axes.as_mut_ptr()) }
    let mask = b & page.mask.get();
    page.mask.set(mask);
    b &= !mask;
    for axis in &mut axes {
        if axis.unsigned_abs() < 32767 / 8 {
            *axis = 0;
        }
    }
    if page.last.replace((b, axes)) != (b, axes) {
        let [lx, ly, rx, ry] = axes;
        let source = format!("window.__dm&&__dm.pad({b},{lx},{ly},{rx},{ry})");
        page.evaluate(from_bytes(source.as_bytes()).0);
    }
}

fn mime(ext: &[u8]) -> &'static CStr {
    match ext {
        b"html" | b"htm" => c"text/html",
        b"css" => c"text/css",
        b"js" => c"text/javascript",
        b"json" => c"application/json",
        b"png" => c"image/png",
        b"jpg" | b"jpeg" => c"image/jpeg",
        b"gif" => c"image/gif",
        b"webp" => c"image/webp",
        b"svg" => c"image/svg+xml",
        b"wav" => c"audio/wav",
        b"mp3" => c"audio/mpeg",
        b"ogg" => c"audio/ogg",
        b"m4a" => c"audio/mp4",
        b"mp4" => c"video/mp4",
        b"webm" => c"video/webm",
        b"woff" => c"font/woff",
        b"woff2" => c"font/woff2",
        b"ttf" => c"font/ttf",
        b"otf" => c"font/otf",
        b"txt" => c"text/plain",
        b"xml" => c"application/xml",
        _ => c"application/octet-stream",
    }
}

unsafe fn request_url(sender: Id) -> Id {
    unsafe { send!(send!(sender, c"request"; Id), c"URL"; Id) }
}

fn font_path() -> Id {
    unsafe {
        let file = getenv(c"DM_SHARED_FONT_EXT".as_ptr());
        let dir = getenv(c"DM_FONT_DIR".as_ptr());
        let path = if !file.is_null() {
            ns(CStr::from_ptr(file))
        } else if !dir.is_null() {
            send!(ns(CStr::from_ptr(dir)), c"stringByAppendingPathComponent:", Id => ns(c"nintendo_ext.ttf"); Id)
        } else {
            NIL
        };
        if path.is_null() { ns(c"") } else { path }
    }
}

unsafe extern "C" fn serve(delegate: Id, _: Id, _: Id, task: Id) {
    unsafe {
        let Some(page) = active(delegate) else {
            let err = send!(class(c"NSError"), c"errorWithDomain:code:userInfo:", Id => NSURLErrorDomain, isize => -999, Id => NIL; Id);
            send!(task, c"didFailWithError:", Id => err; ());
            return;
        };
        let url = request_url(task);
        let path = send!(url, c"path"; Id);
        // Opaque URLs can have no path. Treat them as a missing resource
        // without passing nil to stringByAppendingPathComponent:.
        let mut rel = if path.is_null() {
            ns(c"")
        } else {
            send!(path, c"stringByStandardizingPath"; Id)
        };
        while send!(rel, c"hasPrefix:", Id => ns(c"/"); bool) {
            rel = send!(rel, c"substringFromIndex:", usize => 1; Id);
        }
        let address = send!(url, c"absoluteString"; Id);
        let mut file = send!(page.dir.0, c"stringByAppendingPathComponent:", Id => rel; Id);
        let load = |f| send!(class(c"NSData"), c"dataWithContentsOfFile:", Id => f; Id);
        let mut data = NIL;
        if send!(rel, c"isEqualToString:", Id => ns(c"__dm_font/nintendo_ext.ttf"); bool) {
            file = font_path();
            data = load(file);
        } else if send!(rel, c"length"; usize) != 0
            && !send!(rel, c"containsString:", Id => ns(c".."); bool)
            && send!(file, c"hasPrefix:", Id => page.dir.0; bool)
        {
            data = load(file);
            // Stylesheets can reference files relative to the document's
            // first folder even when their URLs resolve at the scheme root.
            let top = page.top.0;
            if data.is_null()
                && send!(top, c"length"; usize) > 0
                && !send!(top, c"isEqualToString:", Id => ns(c".."); bool)
            {
                let prefix = send!(top, c"stringByAppendingString:", Id => ns(c"/"); Id);
                if !send!(rel, c"hasPrefix:", Id => prefix; bool) {
                    let folder =
                        send!(page.dir.0, c"stringByAppendingPathComponent:", Id => top; Id);
                    data = load(send!(folder, c"stringByAppendingPathComponent:", Id => rel; Id));
                    if !data.is_null() && FALLBACKS.replace(FALLBACKS.get().saturating_add(1)) < 4 {
                        dm_log(
                            c"[dm] web: %s found in the document's folder as %s/%s".as_ptr(),
                            utf8(address),
                            utf8(top),
                            utf8(rel),
                        );
                    }
                }
            }
        }
        let ext = send!(send!(file, c"pathExtension"; Id), c"lowercaseString"; Id);
        let name = utf8(ext);
        let kind = mime(if name.is_null() {
            b""
        } else {
            CStr::from_ptr(name).to_bytes()
        });
        let len = send!(data, c"length"; usize).to_string();
        let headers = send!(class(c"NSMutableDictionary"), c"dictionary"; Id);
        send!(headers, c"setObject:forKey:", Id => ns(kind), Id => ns(c"Content-Type"); ());
        send!(headers, c"setObject:forKey:", Id => from_bytes(len.as_bytes()).0, Id => ns(c"Content-Length"); ());
        let obj = send!(class(c"NSHTTPURLResponse"), c"alloc"; Id);
        let status = if data.is_null() { 404 } else { 200 };
        let resp = Owned(
            send!(obj, c"initWithURL:statusCode:HTTPVersion:headerFields:", Id => url, isize => status, Id => ns(c"HTTP/1.1"), Id => headers; Id),
        );
        if data.is_null() {
            dm_log(
                c"[dm] [RED] web: the page asked for %s, which its document does not have".as_ptr(),
                utf8(address),
            );
            data = send!(class(c"NSData"), c"data"; Id);
        }
        send!(task, c"didReceiveResponse:", Id => resp.0; ());
        send!(task, c"didReceiveData:", Id => data; ());
        send!(task, c"didFinish"; ());
    }
}

// Responses above are synchronous. There is no outstanding work to cancel.
unsafe extern "C" fn stop(_: Id, _: Id, _: Id, _: Id) {}

#[repr(C)]
struct Decision {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Decision, isize),
}
unsafe extern "C" fn policy(delegate: Id, _: Id, _: Id, action: Id, done: *const Decision) {
    unsafe {
        // WKNavigationActionPolicyCancel = 0, Allow = 1. Reply exactly once.
        let reply = |answer| ((*done).invoke)(done, answer);
        let Some(page) = active(delegate) else {
            return reply(0);
        };
        let url = request_url(action);
        let address = send!(url, c"absoluteString"; Id);
        if send!(page.callback.0, c"length"; usize) > 0
            && send!(address, c"hasPrefix:", Id => page.callback.0; bool)
        {
            // The decision handler may release its navigation action.
            let last_url = Owned(objc_retain(address));
            reply(0);
            page.end(3, utf8(last_url.0));
            return;
        }
        let scheme = send!(send!(url, c"scheme"; Id), c"lowercaseString"; Id);
        let allow = [c"dmweb", c"about", c"data", c"blob"]
            .iter()
            .any(|s| send!(scheme, c"isEqualToString:", Id => ns(s); bool));
        if !allow {
            dm_log(
                c"[dm] web: the page went to %s: refused (offline pages stay in their document)"
                    .as_ptr(),
                utf8(address),
            );
        }
        reply(isize::from(allow));
    }
}
unsafe extern "C" fn finished(delegate: Id, _: Id, _: Id, _: Id) {
    if let Some(page) = active(delegate)
        && !page.loaded.replace(true)
    {
        for msg in page.pending.take() {
            page.deliver(msg.0);
        }
    }
}
unsafe extern "C" fn failed(delegate: Id, _: Id, _: Id, _: Id, error: Id) {
    if let Some(page) = active(delegate)
        && !page.loaded.get()
        && !page.closed.replace(true)
    {
        unsafe { dm_web_failed(utf8(send!(error, c"localizedDescription"; Id))) }
    }
}
unsafe extern "C" fn terminated(delegate: Id, _: Id, _: Id) {
    unsafe {
        dm_log(c"[dm] [RED] web: the page's process ended".as_ptr());
        if let Some(page) = active(delegate)
            && !page.closed.replace(true)
        {
            page.stop_input();
            dm_web_ended(4, null());
        }
    }
}
unsafe extern "C" fn script(delegate: Id, _: Id, _: Id, message: Id) {
    let Some(page) = active(delegate).filter(|p| !p.closed.get()) else {
        return;
    };
    unsafe {
        let body = send!(message, c"body"; Id);
        if !send!(body, c"isKindOfClass:", Id => class(c"NSDictionary"); bool) {
            return;
        }
        let get = |key| send!(body, c"objectForKey:", Id => ns(key); Id);
        let kind = get(c"k");
        if !send!(kind, c"isKindOfClass:", Id => class(c"NSString"); bool) {
            return;
        }
        let is = |s| send!(kind, c"isEqualToString:", Id => ns(s); bool);
        let text = || utf8(send!(get(c"d"), c"description"; Id));
        if is(c"msg") {
            let ptr = text();
            let s = if ptr.is_null() {
                c""
            } else {
                CStr::from_ptr(ptr)
            };
            dm_web_message(s.as_ptr(), s.count_bytes());
        } else if is(c"back") {
            if send!(page.web.0, c"canGoBack"; bool) {
                send!(page.web.0, c"goBack"; Id);
            } else {
                page.end(1, null());
            }
        } else if is(c"end") {
            let reason = get(c"r");
            if reason.is_null()
                || send!(reason, c"respondsToSelector:", Id => sel_registerName(c"intValue".as_ptr()); bool)
            {
                page.end(send!(reason, c"intValue"; i32) as u32, null());
            }
        } else if is(c"log") && LOGS.replace(LOGS.get().saturating_add(1)) < 200 {
            dm_log(c"[dm] web: page %s".as_ptr(), text());
        }
    }
}

// WebKit copies the asynchronous completion block. Its copy and dispose
// helpers keep the NSString path alive even if the page closes meanwhile.
#[repr(C)]
struct Snapshot {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Snapshot, Id, Id),
    descriptor: *const Descriptor,
    path: Id,
}
#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut Snapshot, *const Snapshot),
    dispose: unsafe extern "C" fn(*const Snapshot),
}
unsafe extern "C" fn copy_path(dst: *mut Snapshot, src: *const Snapshot) {
    unsafe { (*dst).path = objc_retain((*src).path) }
}
unsafe extern "C" fn drop_path(block: *const Snapshot) {
    unsafe { objc_release((*block).path) }
}
static DESCRIPTOR: Descriptor = Descriptor {
    reserved: 0,
    size: size_of::<Snapshot>(),
    copy: copy_path,
    dispose: drop_path,
};
unsafe extern "C" fn snapshot(block: *const Snapshot, image: Id, error: Id) {
    unsafe {
        let path = (*block).path;
        let tiff = send!(image, c"TIFFRepresentation"; Id);
        let rep = if tiff.is_null() {
            Owned(NIL)
        } else {
            Owned(
                send!(send!(class(c"NSBitmapImageRep"), c"alloc"; Id), c"initWithData:", Id => tiff; Id),
            )
        };
        let props = send!(class(c"NSDictionary"), c"dictionary"; Id);
        let png = send!(rep.0, c"representationUsingType:properties:", usize => 4, Id => props; Id);
        if !send!(png, c"writeToFile:atomically:", Id => path, bool => true; bool) {
            let why = utf8(send!(error, c"localizedDescription"; Id));
            dm_log(
                c"[dm] [RED] webshot: nothing written to %s (%s)".as_ptr(),
                utf8(path),
                if why.is_null() { c"-".as_ptr() } else { why },
            );
        }
    }
}
fn shot(path: Owned) {
    unsafe {
        let Some(page) = current() else {
            dm_log(c"[dm] webshot: no page".as_ptr());
            return;
        };
        let block = Snapshot {
            isa: ptr::addr_of!(_NSConcreteStackBlock).cast(),
            flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
            reserved: 0,
            invoke: snapshot,
            descriptor: &DESCRIPTOR,
            path: path.0,
        };
        send!(page.web.0, c"takeSnapshotWithConfiguration:completionHandler:", Id => NIL, *const Snapshot => &block; ());
    }
}

enum Command {
    Open(u64, Vec<u8>, Vec<u8>, Vec<u8>, bool, Options),
    Show,
    Send(Vec<u8>),
    Shot(Vec<u8>),
    Close,
}
fn enqueue(command: Command) {
    let arg = Box::into_raw(Box::new(command)).cast();
    unsafe { dispatch_async_f(ptr::addr_of!(_dispatch_main_q).cast_mut().cast(), arg, run) }
}
unsafe extern "C" fn run(arg: Id) {
    let pool = unsafe { objc_autoreleasePoolPush() };
    match *unsafe { Box::from_raw(arg.cast::<Command>()) } {
        Command::Open(generation, dir, path, cb, hidden, opts) => Page::open(
            generation,
            from_bytes(&dir),
            from_bytes(&path),
            from_bytes(&cb),
            hidden,
            opts,
        ),
        Command::Show => {
            if let Some(page) = current() {
                page.show(true);
            }
        }
        Command::Send(data) => {
            if let Some(page) = current().filter(|p| !p.closed.get()) {
                let msg = from_bytes(&data);
                if page.loaded.get() {
                    page.deliver(msg.0);
                } else {
                    page.pending.borrow_mut().push(msg);
                }
            }
        }
        Command::Shot(path) => shot(from_bytes(&path)),
        Command::Close => close(),
    }
    unsafe { objc_autoreleasePoolPop(pool) }
}

unsafe fn copy(s: Text) -> Vec<u8> {
    if s.is_null() {
        Vec::new()
    } else {
        unsafe { CStr::from_ptr(s).to_bytes().to_vec() }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn front_web_open(
    dir: Text,
    path: Text,
    callback: Text,
    hidden: i32,
    opts: *const Options,
) -> i32 {
    unsafe {
        if front_metal_layer().is_null() {
            return -1;
        }
        let opts = opts.as_ref().copied().unwrap_or_default();
        enqueue(Command::Open(
            GENERATION.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
            copy(dir),
            copy(path),
            copy(callback),
            hidden != 0,
            opts,
        ));
        0
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_web_show() {
    enqueue(Command::Show)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_web_send(msg: Text, n: usize) {
    let bytes = if msg.is_null() || n > isize::MAX as usize {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(msg.cast::<u8>(), n).to_vec() }
    };
    enqueue(Command::Send(bytes));
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_web_shot(path: Text) {
    enqueue(Command::Shot(unsafe { copy(path) }))
}
#[unsafe(no_mangle)]
extern "C" fn front_web_close() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
    enqueue(Command::Close)
}
#[unsafe(no_mangle)]
extern "C" fn front_web_touch() -> i32 {
    TOUCH.load(Ordering::SeqCst).into()
}
