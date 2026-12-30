//! The real dispatch queues run in a child with synthetic host subsystems.
//! Observe the order of shutdown, the archive budget and any hand-off.
#[path = "../lifecycle.rs"]
mod lifecycle;

use std::{
    env,
    ffi::{c_char, c_void},
    io,
    process::{Child, Command, Stdio},
    sync::{
        Barrier, LazyLock, OnceLock,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};

type Continue = Option<extern "C" fn(*mut c_void)>;
struct Api {
    shutdown: unsafe extern "C" fn(*const c_char),
    then: unsafe extern "C" fn(*const c_char, Continue, *mut c_void),
    has_shell: unsafe extern "C" fn() -> i32,
    install: unsafe extern "C" fn(),
}

unsafe extern "C" {
    fn ref_shutdown(why: *const c_char);
    fn ref_then(why: *const c_char, then: Continue, arg: *mut c_void);
    fn ref_has_shell() -> i32;
    fn ref_install();
    fn dm_host_shutdown(why: *const c_char);
    fn dm_host_shutdown_then(why: *const c_char, then: Continue, arg: *mut c_void);
    fn dm_host_has_shell_quit() -> i32;
    fn dm_term_install();

    fn pthread_main_np() -> i32;
    fn alarm(seconds: u32) -> u32;
    fn kill(pid: i32, signal: i32) -> i32;
}

static PINNED: Api = Api {
    shutdown: ref_shutdown,
    then: ref_then,
    has_shell: ref_has_shell,
    install: ref_install,
};
static NATIVE: Api = Api {
    shutdown: dm_host_shutdown,
    then: dm_host_shutdown_then,
    has_shell: dm_host_has_shell_quit,
    install: dm_term_install,
};

const ROUNDS: usize = 200;
const WATCHDOG: usize = ROUNDS;
const SIGTERM: i32 = 15;
static TEST: OnceLock<(&'static Api, usize)> = OnceLock::new();
static PARKED: LazyLock<Barrier> = LazyLock::new(|| Barrier::new(2));
static DRAIN: LazyLock<Barrier> = LazyLock::new(|| Barrier::new(2));

fn round() -> usize {
    TEST.get().unwrap().1
}
fn signal(i: usize) -> bool {
    i.is_multiple_of(17)
}
fn guest(i: usize) -> bool {
    !signal(i) && i % 4 >= 2
}
fn handoff(i: usize) -> bool {
    !signal(i) && (i % 2 == 1 || i == WATCHDOG)
}
fn stalled(i: usize) -> bool {
    i % 7 == 3
}
fn elapsed_ms(i: usize) -> u64 {
    match i {
        0 => 0,
        1 => 1,
        2 => 1499,
        3 => 1500,
        4 => 9999,
        5 => 10000,
        6 => 10001,
        _ => 1500 + (i as u64 * 173) % 10500,
    }
}

#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let i = round();
    let ms = match CALLS.fetch_add(1, Relaxed) {
        0 => return 22_000_000_000,
        1 if stalled(i) => 1500,
        1 => elapsed_ms(i).min(i as u64),
        _ => elapsed_ms(i),
    };
    22_000_000_000 + ms * 1_000_000 + 999_999
}

#[unsafe(no_mangle)]
extern "C" fn dm_teardown_is_guest_thread() -> i32 {
    // SAFETY: Darwin reports whether this is the initial process thread.
    i32::from(guest(round()) && unsafe { pthread_main_np() } != 0)
}

fn stall() -> ! {
    loop {
        thread::park();
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_teardown_park_self() {
    assert_eq!(dm_teardown_is_guest_thread(), 1);
    println!("park");
    PARKED.wait();
    stall()
}

#[unsafe(no_mangle)]
extern "C" fn hlecount_flush() {
    assert_eq!(dm_teardown_is_guest_thread(), 0);
    if guest(round()) {
        PARKED.wait();
    }
    println!("flush");
}

#[unsafe(no_mangle)]
extern "C" fn dm_rec_finish() {
    println!("record");
    // Reentrant requests must not repeat the shutdown or replace the hand-off.
    let api = TEST.get().unwrap().0;
    unsafe { (api.shutdown)(c"duplicate".as_ptr()) };
}

#[unsafe(no_mangle)]
extern "C" fn dm_cheats_exit() {
    println!("cheats");
}

#[unsafe(no_mangle)]
extern "C" fn dm_audio_suspend(on: i32) {
    assert_eq!(on, 1);
    println!("audio");
}

#[unsafe(no_mangle)]
extern "C" fn dm_gfx_quit_begin() {
    println!("begin");
}

#[unsafe(no_mangle)]
extern "C" fn dm_gfx_suspend(on: i32) {
    assert_eq!(on, 1);
    println!("graphics");
    if stalled(round()) {
        // The quit must progress even though suspend never returns.
        DRAIN.wait();
        stall();
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_gfx_quit(ms: i32) {
    if stalled(round()) {
        DRAIN.wait();
    }
    println!("archive {ms}");
    if round() == WATCHDOG {
        // Only the independent deadline can complete this hand-off.
        stall();
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_session_events_end_quit() {
    println!("quit");
}

#[unsafe(no_mangle)]
extern "C" fn dm_bigstack_teardown() {
    panic!("unexpected mobile shell teardown")
}

extern "C" fn next(arg: *mut c_void) {
    assert_eq!(arg, std::ptr::addr_of!(TEST).cast_mut().cast());
    println!("next");
}

fn child(api: &'static Api, i: usize) -> ! {
    assert!(TEST.set((api, i)).is_ok());
    // SAFETY: all arguments are process-lifetime values. This child alone
    // owns its signal dispositions and guard alarm.
    unsafe {
        alarm(if i == WATCHDOG { 16 } else { 5 });
        assert_eq!((api.has_shell)(), 0);
        if signal(i) {
            for _ in 0..=i % 4 {
                (api.install)();
            }
            // GCD installs the source asynchronously. Keep requesting a
            // quit until it takes over, testing duplicate signal handling.
            loop {
                assert_eq!(kill(std::process::id() as i32, SIGTERM), 0);
                thread::park_timeout(Duration::from_millis(10));
            }
        }
        if handoff(i) {
            (api.then)(
                c"next".as_ptr(),
                Some(next),
                std::ptr::addr_of!(TEST).cast_mut().cast(),
            );
        } else {
            (api.shutdown)(c"SIGTERM".as_ptr());
        }
    }
    panic!("shutdown returned")
}

fn launch(side: &str, i: usize) -> io::Result<Child> {
    Command::new(env::current_exe()?)
        .arg(side)
        .arg(i.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

fn trace(child: Child, i: usize) -> io::Result<String> {
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "round {i}, {}: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let log = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        log.contains("graphics not suspended in 1.5 seconds"),
        stalled(i),
        "drain in round {i}: {log}"
    );
    assert_eq!(
        log.contains("graceful exit not done in 10.5 seconds"),
        i == WATCHDOG,
        "deadline in round {i}: {log}"
    );
    Ok(String::from_utf8(output.stdout).unwrap())
}

fn compare(i: usize, c: Child, rust: Child) -> io::Result<()> {
    let expected = format!(
        "{}flush\nrecord\ncheats\naudio\nbegin\ngraphics\narchive {}\nquit\n{}",
        if guest(i) { "park\n" } else { "" },
        10000_u64.saturating_sub(elapsed_ms(i)),
        if handoff(i) { "next\n" } else { "" }
    );
    let reference = trace(c, i)?;
    assert_eq!(reference, expected, "pinned round {i}");
    assert_eq!(trace(rust, i)?, reference, "Rust round {i}");
    Ok(())
}

fn main() -> io::Result<()> {
    if let Some(side) = env::args().nth(1) {
        let api = if side == "rust" { &NATIVE } else { &PINNED };
        child(api, env::args().nth(2).unwrap().parse().unwrap());
    }
    let c = launch("pinned", WATCHDOG)?;
    let rust = launch("rust", WATCHDOG)?;
    for i in 0..ROUNDS {
        compare(i, launch("pinned", i)?, launch("rust", i)?)?;
    }
    compare(WATCHDOG, c, rust)?;
    println!("200 lifecycle traces and a stalled archive hand-off matched the pinned host");
    Ok(())
}
