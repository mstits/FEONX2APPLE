//! Every event destination and bundle is private to this check. Test
//! processes receive a fresh environment, including for the disabled cases.
mod parity;
use parity::{Rng, paired};
use std::{
    env,
    ffi::{CString, c_char},
    fs,
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::Barrier,
};

paired! {
    fn dm_session_events_init(base: *const c_char, title: *const c_char, register: i32);
    fn dm_session_events_start();
    fn dm_session_events_end_quit();
    fn dm_session_events_end_crash_sig(sig:i32);
    fn dm_session_events_end_crash_exit(code:i32);
    fn dm_session_events_end_gpu_lost();
    fn dm_session_events_end_boot_failed();
    fn dm_session_events_teardown();
}
unsafe extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    fn raise(sig: i32) -> i32;
    fn alarm(seconds: u32) -> u32;
    fn __error() -> *mut i32;
}

fn normalized(path: &Path) -> Vec<String> {
    let bytes = fs::read_to_string(path).unwrap();
    assert!(bytes.ends_with('\n'));
    bytes
        .lines()
        .map(|line| {
            let (head, rest) = line.split_once(",\"t\":").unwrap();
            assert!(matches!(
                head,
                r#"{"schema":1,"ev":"start""# | r#"{"schema":1,"ev":"end""#
            ));
            let (time, tail) = rest.split_once(",\"pid\":").unwrap();
            let (s, ms) = time.split_once('.').unwrap();
            assert!(s.parse::<u64>().unwrap() > 0);
            assert_eq!(ms.len(), 3);
            assert!(ms.parse::<u16>().unwrap() < 1000);
            assert!(tail.starts_with(&format!("{},", std::process::id())));
            format!("{head},{tail}")
        })
        .collect()
}

fn compare(dir: &Path) {
    let original = dir.join("original");
    let rust = dir.join("rust");
    fs::create_dir(&original).unwrap();
    fs::create_dir(&rust).unwrap();
    let cbase = CString::new(original.as_os_str().as_encoded_bytes()).unwrap();
    let rbase = CString::new(rust.as_os_str().as_encoded_bytes()).unwrap();
    let mut rng = Rng(0x5139c5);
    let mut lines = 0;
    for i in 0..200 {
        let started = i % 2 == 0;
        let kind = (i / 2) % 7;
        let title = match i % 6 {
            0 => String::new(),
            1 => format!("fixture-{i}\\\"\n\t\r\x08\x0c\x01"),
            2 => "\x1f".repeat(65),
            3 => "Synthetic 試験".to_string(),
            _ => format!("sample-{i}"),
        };
        let title = CString::new(title).unwrap();
        let code = match i % 5 {
            0 => i32::MIN,
            1 => i32::MAX,
            2 => 0,
            _ => rng.word() as i32,
        };
        macro_rules! exercise {
            ($api:ident, $base:ident) => {{
                use $api as side;
                unsafe {
                    side::dm_session_events_init($base.as_ptr(), title.as_ptr(), 0);
                    side::dm_session_events_init($base.as_ptr(), c"ignored".as_ptr(), 0);
                    if started {
                        side::dm_session_events_start();
                        side::dm_session_events_start();
                    }
                    match kind {
                        0 => side::dm_session_events_end_quit(),
                        1 => side::dm_session_events_end_crash_sig(code),
                        2 => side::dm_session_events_end_crash_exit(code),
                        3 => side::dm_session_events_end_gpu_lost(),
                        4 => side::dm_session_events_end_boot_failed(),
                        5 => (),
                        _ => {
                            side::dm_session_events_end_boot_failed();
                            side::dm_session_events_start();
                            side::dm_session_events_end_quit();
                            side::dm_session_events_end_crash_exit(0);
                        }
                    }
                    side::dm_session_events_teardown();
                    side::dm_session_events_teardown();
                }
            }};
        }
        exercise!(reference, cbase);
        exercise!(native, rbase);
        lines += if started {
            2
        } else {
            usize::from(!matches!(kind, 0 | 5))
        };
    }
    let reference = normalized(&original.join("events"));
    let actual = normalized(&rust.join("events"));
    assert_eq!(reference.len(), lines);
    assert_eq!(actual.len(), lines);
    for (a, b) in actual.iter().zip(reference) {
        assert_eq!(a, &b);
    }
}

fn contention(dir: &Path) {
    let base = CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
    let barrier = Barrier::new(9);
    std::thread::scope(|scope| {
        for i in 0..8 {
            let gate = &barrier;
            scope.spawn(move || {
                for _ in 0..200 {
                    gate.wait();
                    unsafe {
                        match i % 4 {
                            0 => native::dm_session_events_end_gpu_lost(),
                            1 => native::dm_session_events_end_quit(),
                            2 => native::dm_session_events_end_crash_exit(123),
                            _ => native::dm_session_events_teardown(),
                        }
                    }
                    gate.wait();
                }
            });
        }
        for _ in 0..200 {
            unsafe {
                native::dm_session_events_init(base.as_ptr(), ptr::null(), 0);
                native::dm_session_events_start();
            }
            barrier.wait();
            barrier.wait();
            unsafe {
                native::dm_session_events_teardown();
            }
        }
    });
    let events = normalized(&dir.join("events"));
    assert_eq!(events.len(), 400);
    for pair in events.chunks_exact(2) {
        assert!(pair[0].contains("\"start\""));
        assert!(pair[1].contains("\"end\""));
        assert!(!pair[1].contains("title_id"));
    }
}

extern "C" fn handler(sig: i32) {
    unsafe {
        native::dm_session_events_end_crash_sig(sig);
    }
}

fn child(dir: &Path, mode: &str) {
    unsafe {
        alarm(20);
    }
    match mode {
        "compare" => return compare(dir),
        "race" => return contention(dir),
        _ => {}
    }
    unsafe {
        let base = CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
        let base = if mode == "absolute" {
            c"/ignored".as_ptr()
        } else {
            base.as_ptr()
        };
        native::dm_session_events_init(base, c"fallback".as_ptr(), i32::from(mode != "manual"));
        if !matches!(mode, "cancel" | "prestart") {
            native::dm_session_events_start();
        }
        if matches!(mode, "signal" | "prestart") {
            const SIGUSR1: i32 = 30; // Darwin
            assert_ne!(signal(SIGUSR1, handler), usize::MAX);
            *__error() = 123;
            assert_eq!(raise(SIGUSR1), 0);
            assert_eq!(*__error(), 123);
            native::dm_session_events_end_quit();
        }
    }
    // Normal process exit, including real atexit registrations.
}

fn main() {
    let dir = PathBuf::from(env::args_os().nth(1).unwrap());
    if let Some(mode) = env::args().nth(2) {
        child(&dir, &mode);
        return;
    }
    let exe = env::current_exe().unwrap();
    let app = dir.join("Fixture.app/Contents");
    fs::create_dir_all(app.join("MacOS")).unwrap();
    fs::write(
        app.join("Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>fixture</string>
<key>CFBundleIdentifier</key><string>org.example.synthetic</string>
<key>CFBundleShortVersionString</key><string>1.2.3</string>
<key>DMTitleID</key><string>fixture-title</string>
<key>DMCommit</key><string>synthetic-revision</string>
<key>DMChain</key><string>fixture&amp;chain</string>
</dict></plist>"#,
    )
    .unwrap();
    let bundle = app.join("MacOS/fixture");
    fs::copy(&exe, &bundle).unwrap();
    for mode in [
        "compare", "race", "absent", "empty", "long", "bad", "absolute", "cancel", "manual",
        "signal", "prestart", "bundle",
    ] {
        let root = dir.join(mode);
        fs::create_dir(&root).unwrap();
        let path = root.join("events");
        let mut cmd = Command::new(if mode == "bundle" { &bundle } else { &exe });
        cmd.env_clear()
            .env("HOME", &root)
            .env("TMPDIR", &root)
            .current_dir(&root)
            .arg(&root)
            .arg(mode);
        match mode {
            "absent" => {}
            "empty" => {
                cmd.env("DM_EVENTS", "");
            }
            "long" => {
                cmd.env("DM_EVENTS", "x".repeat(1200));
            }
            "bad" => {
                cmd.env("DM_EVENTS", "missing/events");
            }
            "absolute" => {
                cmd.env("DM_EVENTS", &path);
            }
            _ => {
                cmd.env("DM_EVENTS", "events");
            }
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{mode} {:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        match mode {
            "compare" | "race" => continue,
            "absent" | "empty" | "long" | "bad" => {
                assert!(!path.exists());
                continue;
            }
            _ => {}
        }
        let events = fs::read_to_string(path).unwrap();
        let lines: Vec<_> = events.lines().collect();
        let expected = match mode {
            "cancel" => 0,
            "manual" | "prestart" => 1,
            _ => 2,
        };
        assert_eq!(lines.len(), expected, "{mode}");
        if expected == 0 {
            continue;
        }
        if mode == "bundle" {
            assert!(lines[0].contains(r#""title_id":"fixture-title","version":"1.2.3","commit":"synthetic-revision","chain":"fixture&chain""#),"{events}");
        } else {
            assert!(lines[0].contains(r#""title_id":"fallback""#));
        }
        if matches!(mode, "signal" | "prestart") {
            assert!(
                lines
                    .last()
                    .unwrap()
                    .contains(r#""outcome":"crash","sig":30"#)
            );
        } else if mode != "manual" {
            assert!(lines[1].contains(r#""outcome":"quit""#));
        }
    }
    println!(
        "Session events: 200 paired lifecycles, 200 concurrent shutdowns, opt-in, bundle, atexit and signal checks passed"
    );
}
