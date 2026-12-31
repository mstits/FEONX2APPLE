//! Compare private Mac handoff plans before the shutdown callback.
#![allow(dead_code)]
use std::ffi::{CStr, CString, c_char, c_void};
type Text = *const c_char;
type Ptr = *mut c_void;
unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn base_id() -> u64;
}
fn env_var(key: &CStr) -> Option<CString> {
    use std::os::unix::ffi::OsStrExt;
    std::env::var_os(key.to_str().ok()?).map(|s| CString::new(s.as_bytes()).unwrap())
}
// Only the current program ID is consulted by the planner. Match the
// upstream test's default exactly. No application registry is needed.
struct Game {
    program_id: u64,
    name: Text,
}
fn dm_game_cur() -> *const Game {
    thread_local! {
        static CURRENT:Game = Game{program_id:unsafe{base_id()},name:std::ptr::null()};
    }
    CURRENT.with(std::ptr::from_ref)
}
fn dm_game_by_program(_: i32) -> *const Game {
    dm_game_cur()
}
fn dm_game_program_count() -> i32 {
    1
}
fn fatal(_: &CStr) -> ! {
    std::process::abort()
}

mod launch {
    include!(env!("FEO_OE_PLAN"));
    unsafe extern "C" {
        fn base_plan(index: i32, p: Text, n: usize, relaunch: i32) -> i32;
        fn controls(fs: i32, retired: i32, users: u32);
        fn base_exe() -> Text;
        fn base_cwd() -> Text;
        fn base_args() -> *const Text;
        fn base_vars() -> *const Text;
    }
    fn words(mut a: *const Text) -> Vec<CString> {
        let mut result = Vec::new();
        unsafe {
            while !(*a).is_null() {
                result.push(CStr::from_ptr(*a).to_owned());
                a = a.add(1);
            }
        }
        result
    }
    fn verify(i: i32, index: i32, relaunch: bool) {
        let param = (0..(i % 71))
            .map(|k| (k * 31 + i) as u8)
            .collect::<Vec<_>>();
        let param = if relaunch { &[][..] } else { &param };
        let file = "launch_param.bin";
        unsafe {
            controls(i % 3 - 1, (i >> 2) & 1, (i % 13) as u32);
            fs::write(file, b"earlier").unwrap();
            let ok = base_plan(
                index,
                param.as_ptr().cast(),
                param.len(),
                i32::from(relaunch),
            );
            let expected = fs::read(file).unwrap();
            fs::write(file, b"earlier").unwrap();
            let got = plan(index, param, relaunch);
            assert_eq!(ok != 0, got.is_ok(), "{i}: {index}");
            assert_eq!(expected, fs::read(file).unwrap(), "{i}");
            if let Ok(actual) = got {
                assert_eq!(CStr::from_ptr(base_exe()), actual.exe.as_c_str(), "{i}");
                assert_eq!(
                    if base_cwd().is_null() {
                        None
                    } else {
                        Some(CStr::from_ptr(base_cwd()))
                    },
                    actual.cwd.as_deref(),
                    "{i}"
                );
                assert_eq!(words(base_args()), words(actual.argv.ptrs.as_ptr()), "{i}");
                assert_eq!(words(base_vars()), words(actual.env.ptrs.as_ptr()), "{i}");
            }
        }
    }
    pub(super) fn tests() {
        let path = "programs.tsv";
        let here = std::env::current_dir().unwrap();
        let here = here.to_str().unwrap();
        unsafe {
            for (k, v) in [
                ("T1", "stale"),
                ("T2", "stale"),
                ("DM_LAUNCH_PARAM", "stale"),
                ("DM_RELAUNCH", "1"),
                ("DM_PREV_PROGRAM", "5"),
                ("DM_OPEN_USERS", "ff"),
                ("DM_FULLSCREEN", "1"),
                ("DM_SAVE_SYNC_CHOICE", "offline"),
            ] {
                std::env::set_var(k, v);
            }
        }
        let cur = current();
        for i in 0..256 {
            let row0 = format!("0\texe=/tmp/unit0\targ=hello world\tcwd={here}\tT1=a{i}\n");
            let row1 = format!("1\texe=/tmp/unit{i}\targ=héllo\tcwd={here}\tT2=b{i}\n");
            let orig = format!("ignored\n{row0}{row1}");
            unsafe {
                std::env::set_var("DM_PROGRAMS", path);
            }
            let (table, index, relaunch) = match i % 16 {
                0 => (orig, 0, false),
                1 => (orig, 1, false),
                2 => (orig, 17, false),
                3 => (orig, 0, true),
                4 => (row1, 17, false),
                5 => (row1, 0, true),
                6 => (orig.replace("arg=", ""), 1, false),
                7 => (orig.replace("exe=", ""), 1, false),
                8 => (orig.replace("cwd=", ""), 1, false),
                9 => (format!("{orig}{row0}"), 0, true),
                10 => (
                    format!(
                        "{row0}{row1}\n1\texe=other\targ=two\tcwd={here}\tT1=middle\tT1=last\n"
                    ),
                    1,
                    false,
                ),
                11 => {
                    unsafe { std::env::remove_var("DM_PROGRAMS") };
                    (orig, cur, false)
                }
                12 => {
                    unsafe { std::env::remove_var("DM_PROGRAMS") };
                    (orig, cur + 1, false)
                }
                13 => {
                    unsafe { std::env::remove_var("DM_PROGRAMS") };
                    (orig, 0, true)
                }
                14 => (format!("{}{}", row0.repeat(64), row1), 1, false),
                _ => (
                    orig.replace(
                        "T1=a",
                        &(0..100)
                            .map(|j| format!("T{j}=hello\t"))
                            .collect::<String>(),
                    ),
                    0,
                    false,
                ),
            };
            fs::write(path, table.as_bytes()).unwrap();
            verify(i, index, relaunch);
        }
        println!(
            "256 macOS launch plans matched C state, arguments, environment, and parameter files"
        );
    }
}
fn main() {
    launch::tests();
}
