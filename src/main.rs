#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("FEONX2APPLE requires Apple silicon and macOS");
mod hardware;
mod jobs;
use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString, NSTimer, NSURL, ns_string,
};
use std::{
    cell::{OnceCell, RefCell},
    path::PathBuf,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activity {
    Idle,
    Building,
    Watching,
    Playing,
}

struct Panel {
    window: Retained<NSWindow>,
    status: Retained<NSTextField>,
    devices: Retained<NSTextField>,
    build: Retained<NSButton>,
    play: Retained<NSButton>,
    cancel: Retained<NSButton>,
    bake: Retained<NSButton>,
    cache: Retained<NSButton>,
    hud: Retained<NSButton>,
    mute: Retained<NSButton>,
    host_cap: Retained<NSButton>,
}
impl Panel {
    fn play_options(&self) -> jobs::PlayOptions {
        jobs::PlayOptions {
            hud: self.hud.state() == 1,
            mute: self.mute.state() == 1,
            host_cap: self.host_cap.state() == 1,
        }
    }

    fn smoke_test(&self) {
        assert!(self.play_options().host_cap);
        for enabled in [false, true] {
            // The live main-thread checkbox targets this window's delegate.
            unsafe { self.host_cap.performClick(None) };
            assert_eq!(self.play_options().host_cap, enabled);
            let status = self.status.stringValue().to_string();
            assert!(status.starts_with(if enabled {
                "Host cap on"
            } else {
                "Host cap off"
            }));
        }
        for index in 0..200 {
            self.host_cap.setState(index % 2);
            self.activity(Activity::Building);
            assert!(!self.host_cap.isEnabled());
            assert!(!self.play.isEnabled() && self.cancel.isEnabled() && !self.cache.isEnabled());
            assert_eq!(self.build.title().to_string(), "Building…");
            self.activity(Activity::Watching);
            assert!(!self.host_cap.isEnabled());
            assert!(!self.cancel.isEnabled() && !self.build.isEnabled());
            assert_eq!(
                self.window.title().to_string(),
                "FEONX2APPLE — Build in progress"
            );
            self.activity(Activity::Playing);
            assert!(!self.host_cap.isEnabled());
            assert!(!self.cancel.isEnabled() && !self.play.isEnabled());
            self.activity(Activity::Idle);
            assert!(self.host_cap.isEnabled());
            assert_eq!(self.play_options().host_cap, index % 2 == 1);
            assert_eq!(self.build.title().to_string(), "Build from NUP or Folder…");
            assert_eq!(self.window.title().to_string(), "FEONX2APPLE");
            assert!(self.build.isEnabled() && self.bake.state() == 1);
            assert!(self.cache.isEnabled() && self.cache.state() == 0);
        }
    }

    fn message(&self, s: &str) {
        self.status.setStringValue(&NSString::from_str(s))
    }
    fn activity(&self, activity: Activity) {
        let building = matches!(activity, Activity::Building | Activity::Watching);
        self.window.setTitle(if building {
            ns_string!("FEONX2APPLE — Build in progress")
        } else {
            ns_string!("FEONX2APPLE")
        });
        self.build.setTitle(if building {
            ns_string!("Building…")
        } else {
            ns_string!("Build from NUP or Folder…")
        });
        for button in [
            &self.build,
            &self.play,
            &self.bake,
            &self.cache,
            &self.hud,
            &self.mute,
            &self.host_cap,
        ] {
            button.setEnabled(activity == Activity::Idle)
        }
        self.cancel.setEnabled(activity == Activity::Building);
    }
}
#[derive(Default)]
struct State {
    panel: OnceCell<Panel>,
    job: RefCell<Option<jobs::Running>>,
    watch: RefCell<Option<jobs::Watch>>,
}
define_class!(
 // NSObject has no additional subclass requirements. AppKit owns the main event loop.
 #[unsafe(super=NSObject)]
 #[thread_kind=MainThreadOnly]
 #[ivars=State]
 struct Delegate;
 unsafe impl NSObjectProtocol for Delegate{}
 unsafe impl NSApplicationDelegate for Delegate{
 #[unsafe(method(applicationDidFinishLaunching:))]
 fn launch(&self,_:&NSNotification){self.show();
     if std::env::args_os().nth(1).is_some_and(|a|a=="--smoke-test"){
         let panel=self.panel();
         panel.smoke_test();
         println!("{}",panel.devices.stringValue());
         NSApplication::sharedApplication(self.mtm()).terminate(None);
     } else { self.follow_build(); }
 }
 #[unsafe(method(applicationShouldTerminate:))]
 fn quit(&self,_:&NSApplication)->NSApplicationTerminateReply{
 if self.ivars().job.borrow().is_some(){
         self.panel().message("Wait for the current task or cancel the build before quitting.");
         NSApplicationTerminateReply::TerminateCancel
     }else{
         NSApplicationTerminateReply::TerminateNow
     }
 }
 }
 unsafe impl NSWindowDelegate for Delegate{
 #[unsafe(method(windowShouldClose:))]
 fn close(&self,_:&AnyObject)->bool{NSApplication::sharedApplication(self.mtm()).terminate(None);false}
 }
 impl Delegate{
 #[unsafe(method(build:))]
 fn build(&self,_:&NSButton){self.choose(true)}
 #[unsafe(method(play:))]
 fn play(&self,_:&NSButton){self.choose(false)}
 #[unsafe(method(capChanged:))]
 fn cap_changed(&self,sender:&NSButton){
     self.panel().message(if sender.state()==1 {
         "Host cap on. Next launch uses the configured frame rate."
     }else{
         "Host cap off. Next launch uses the game's own timing, which may be slower."
     })
 }
 #[unsafe(method(refresh:))]
 fn refresh(&self,_:&NSButton){self.panel().devices.setStringValue(&NSString::from_str(&hardware::summary()))}
 #[unsafe(method(games:))]
 fn open_games(&self,sender:&NSButton){self.games(sender)}
 #[unsafe(method(cancel:))]
 fn stop_job(&self,sender:&NSButton){self.cancel(sender)}
 #[unsafe(method(tick:))]
 fn poll(&self,timer:&NSTimer){self.tick(timer)}

 }
);
fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}
impl Delegate {
    fn games(&self, _: &NSButton) {
        let result = jobs::root().and_then(|dir| {
            let path = dir.join("Games");
            std::fs::create_dir_all(&path)?;
            std::process::Command::new("/usr/bin/open")
                .arg(path)
                .spawn()
                .map(|mut child| {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                })
        });
        if let Err(e) = result {
            self.panel().message(&e.to_string())
        }
    }
    fn cancel(&self, _: &NSButton) {
        if self
            .ivars()
            .job
            .borrow()
            .as_ref()
            .is_some_and(jobs::Running::cancel)
        {
            self.panel().cancel.setEnabled(false);
        }
    }
    fn start_timer(&self) {
        // Let AppKit paint the acknowledgement before the first progress
        // update. The run loop retains this timer until completion.
        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.5,
                self,
                sel!(tick:),
                None,
                true,
            );
        }
    }

    fn follow_build(&self) -> bool {
        if self.ivars().watch.borrow().is_some() {
            return true;
        }
        let Some(watch) = jobs::Watch::active() else {
            return false;
        };
        self.ivars().watch.replace(Some(watch));
        let p = self.panel();
        // This window does not own the worker. Closing it must be safe.
        p.activity(Activity::Watching);
        p.message("Following the active build…");
        self.start_timer();
        true
    }

    fn tick(&self, timer: &NSTimer) {
        let mut watch = self.ivars().watch.borrow_mut();
        if let Some(observer) = watch.as_mut() {
            let p = self.panel();
            if let Some(message) = observer.status() {
                p.message(&message);
            } else {
                watch.take();
                timer.invalidate();
                p.activity(Activity::Idle);
                p.message("Background build ended. Open Games to check the result.");
            }
            return;
        }
        drop(watch);
        let mut active = self.ivars().job.borrow_mut();
        let Some(job) = active.as_mut() else {
            timer.invalidate();
            return;
        };
        match job.poll() {
            None => {}
            Some(jobs::Update::Active { text, cancellable }) => {
                drop(active);
                self.panel().cancel.setEnabled(cancellable);
                self.panel().message(&text);
            }
            Some(jobs::Update::Finished(text)) => {
                active.take();
                drop(active);
                timer.invalidate();
                self.panel().activity(Activity::Idle);
                self.panel().message(&text);
                self.follow_build();
            }
        }
    }
    fn panel(&self) -> &Panel {
        self.ivars().panel.get().unwrap()
    }
    fn choose(&self, build: bool) {
        if self.ivars().job.borrow().is_some() || self.follow_build() {
            return;
        }
        let p = self.panel();
        let picker = NSOpenPanel::openPanel(self.mtm());
        picker.setCanChooseFiles(true);
        picker.setResolvesAliases(false);
        picker.setCanChooseDirectories(build);
        picker.setPrompt(Some(if build {
            ns_string!("Build")
        } else {
            ns_string!("Play")
        }));
        picker.setMessage(Some(if build {
            ns_string!("Choose a trusted .nup file or an extracted game folder containing exefs and romfs.")
        } else {
            ns_string!("Choose a trusted nxnative Mac app. Ad hoc signatures do not identify the publisher.")
        }));
        if !build && let Ok(root) = jobs::root() {
            picker.setDirectoryURL(Some(&NSURL::fileURLWithPath(&NSString::from_str(
                &root.join("Games").to_string_lossy(),
            ))))
        }
        if picker.runModal() != NSModalResponseOK {
            return;
        }
        let Some(path) = picker
            .URL()
            .and_then(|url| url.path())
            .map(|s| PathBuf::from(s.to_string()))
        else {
            p.message("Unable to read the selected path.");
            return;
        };
        if self.follow_build() {
            return;
        }
        p.message(if build {
            "Selection received. Checking build input…"
        } else {
            "Selection received. Verifying app signature…"
        });
        let job = if build {
            jobs::Job::Build {
                source: path,
                prebake: p.bake.state() == 1,
                keep_cache: p.cache.state() == 1,
            }
        } else {
            jobs::Job::Play(path, p.play_options())
        };
        match job.start() {
            Err(e) => p.message(&e.to_string()),
            Ok(running) => {
                self.ivars().job.replace(Some(running));
                p.activity(if build {
                    Activity::Building
                } else {
                    Activity::Playing
                });
                self.start_timer();
            }
        }
    }
    fn show(&self) {
        let m = self.mtm();
        let app = NSApplication::sharedApplication(m);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        let menu = NSMenu::new(m);
        let item = NSMenuItem::new(m);
        menu.addItem(&item);
        let sub = NSMenu::new(m);
        unsafe {
            sub.addItem(&NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(m),
                ns_string!("Quit FEONX2APPLE"),
                Some(sel!(terminate:)),
                ns_string!("q"),
            ));
        }
        item.setSubmenu(Some(&sub));
        app.setMainMenu(Some(&menu));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(m),
                rect(0., 0., 590., 427.),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // Panel holds the strong reference for the delegate lifetime.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("FEONX2APPLE"));
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        let view = window.contentView().unwrap();
        let label = |text: &str, y: f64, h: f64, size: f64, bold: bool| {
            let field = NSTextField::wrappingLabelWithString(&NSString::from_str(text), m);
            field.setFrame(rect(28., y, 533., h));
            let font = if bold {
                NSFont::boldSystemFontOfSize(size)
            } else {
                NSFont::systemFontOfSize(size)
            };
            field.setFont(Some(&font));
            if !bold {
                field.setTextColor(Some(&NSColor::secondaryLabelColor()))
            }
            view.addSubview(&field);
            field
        };
        let button = |name: &str, x: f64, y: f64, w: f64, action: Option<Sel>| {
            let title = NSString::from_str(name);
            // All selectors below are unary methods with an NSButton argument.
            let b = unsafe {
                if action.is_some() {
                    NSButton::buttonWithTitle_target_action(&title, Some(self), action, m)
                } else {
                    NSButton::checkboxWithTitle_target_action(&title, None, None, m)
                }
            };
            b.setFrame(rect(x, y, w, 32.));
            view.addSubview(&b);
            b
        };
        label("FEONX2APPLE", 363., 40., 29., true);
        let devices = label(&hardware::summary(), 282., 73., 14., false);
        button("Refresh", 453., 362., 110., Some(sel!(refresh:)));
        label("Build for this Mac", 243., 26., 17., true);
        let bake = button("Precompile Metal pipelines", 26., 209., 303., None);
        bake.setState(1);
        let cache = button("Keep build cache for reuse", 26., 182., 303., None);
        cache.setState(0);
        let build = button(
            "Build from NUP or Folder…",
            350.,
            210.,
            214.,
            Some(sel!(build:)),
        );
        label("Play a Mac build", 157., 26., 17., true);
        let hud = button("Metal HUD", 26., 123., 116., None);
        let mute = button("Mute audio", 145., 123., 116., None);
        // capChanged: takes the sending checkbox and runs on the main thread.
        let host_cap = unsafe {
            NSButton::checkboxWithTitle_target_action(
                ns_string!("Host FPS cap"),
                Some(self),
                Some(sel!(capChanged:)),
                m,
            )
        };
        host_cap.setFrame(rect(270., 123., 132., 32.));
        host_cap.setState(1);
        view.addSubview(&host_cap);
        let play = button("Play…", 410., 124., 154., Some(sel!(play:)));
        let status = label(
            "Ready. Build only from files you own and trust.",
            61.,
            52.,
            15.,
            true,
        );
        status.setTextColor(Some(&NSColor::labelColor()));
        button("Open Games", 23., 19., 148., Some(sel!(games:)));
        let cancel = button("Cancel Build", 416., 19., 148., Some(sel!(cancel:)));
        cancel.setEnabled(false);
        let _ = self.ivars().panel.set(Panel {
            window,
            status,
            devices,
            build,
            play,
            cancel,
            bake,
            cache,
            hud,
            mute,
            host_cap,
        });
        let window = &self.panel().window;
        window.center();
        window.makeKeyAndOrderFront(None);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
}
fn main() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--check-input") {
        let Some(path) = args.next().filter(|_| args.next().is_none()) else {
            eprintln!("Usage: feonx2apple --check-input PATH");
            std::process::exit(2);
        };
        match jobs::input(std::path::Path::new(&path)) {
            Ok(file) if file.is_file() => println!(
                "NUP v1 header and table of contents verified. Payloads were not extracted or executed."
            ),
            Ok(_) => println!("Extracted folder layout verified."),
            Err(error) => {
                eprintln!("Input rejected. {error}");
                std::process::exit(1)
            }
        }
        return;
    }
    let m = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(m);
    let delegate: Retained<Delegate> = unsafe {
        let obj = Delegate::alloc(m).set_ivars(State::default());
        msg_send![super(obj), init]
    };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run()
}
