//! Compare every public record field, program selection, failed reload and
//! ownership transition with the pinned host. No game data is used.
#[path = "../game_profile.rs"]
mod native;
#[path = "../profile.rs"]
mod profile;
use profile::Game;
use std::{
    env,
    ffi::{CStr, CString, c_char},
    fs,
    mem::MaybeUninit,
    path::PathBuf,
    ptr,
};

unsafe extern "C" {
    fn ref_dm_game_default_fill(g: *mut Game);
    fn ref_dm_game_init(dir: *const c_char) -> i32;
    fn ref_dm_game_load_file(path: *const c_char) -> i32;
    fn ref_dm_game_by_program(index: i32) -> *const Game;
    fn ref_dm_game_cur() -> *const Game;
    fn ref_dm_game_program_count() -> i32;
    fn ref_dm_game_set_override(g: *const Game);
    fn ref_dm_game_app_title_id() -> *const c_char;
    fn ref_dm_game_is_loaded_from_file() -> i32;
    fn ref_dm_game_teardown();
}

unsafe fn same(a: *const c_char, b: *const c_char) {
    assert_eq!(a.is_null(), b.is_null());
    if !a.is_null() {
        assert_eq!(unsafe { CStr::from_ptr(a) }, unsafe { CStr::from_ptr(b) });
    }
}

unsafe fn compare(a: *const Game, b: *const Game) {
    assert_eq!(a.is_null(), b.is_null());
    if a.is_null() {
        return;
    }
    let (a, b) = unsafe { (&*a, &*b) };
    macro_rules! scalar {
        ($($key:ident),+) => {$(assert_eq!(a.$key,b.$key,stringify!($key));)+};
    }
    scalar!(
        program,
        program_id,
        nmod,
        nbuilds,
        nversions,
        mem_reserve,
        mem_alias,
        mem_alias_align,
        mem_stack,
        app_pool,
        mem_used,
        sys_resource,
        mem_39bit,
        stdalloc_cap,
        snowdrop_large,
        snowdrop_512k,
        snowdrop_64k,
        present_display,
        core_preempt,
        fps_target,
        fps_max,
        fps_hold,
        ue_texture_pool,
        present_snap,
        shared_font_ttf,
        pad_layout,
        opmode,
        perf_boost,
        shader_key_skip_off,
        shader_key_skip_len,
        invalidate_wait,
        upscaler_n,
        nvn_api_major,
        nvn_api_minor
    );
    unsafe {
        for (left, right) in [
            (a.id, b.id),
            (a.title_id, b.title_id),
            (a.name, b.name),
            (a.romfs_marker, b.romfs_marker),
            (a.args, b.args),
            (a.env, b.env),
            (a.launch_param, b.launch_param),
            (a.ue_fps_cvar, b.ue_fps_cvar),
            (a.upscaler_keys, b.upscaler_keys),
        ] {
            same(left, right);
        }
        for (l, r) in a.modules.iter().zip(&b.modules) {
            same(*l, *r);
        }
        for (l, r) in a
            .builds
            .iter()
            .chain(&a.versions)
            .zip(b.builds.iter().chain(&b.versions))
        {
            same(l.key, r.key);
            same(l.val, r.val);
        }
    }
}
unsafe fn check() {
    unsafe {
        assert_eq!(native::dm_game_program_count(), ref_dm_game_program_count());
        assert_eq!(
            native::dm_game_is_loaded_from_file(),
            ref_dm_game_is_loaded_from_file()
        );
        compare(native::dm_game_cur(), ref_dm_game_cur());
        same(native::dm_game_app_title_id(), ref_dm_game_app_title_id());
        for index in [-1, 0, 1, 2, 3, 6, 17] {
            compare(
                native::dm_game_by_program(index),
                ref_dm_game_by_program(index),
            );
        }
    }
}

fn section(index: usize, i: usize) -> String {
    let n = i * 4 + index + 1;
    format!(
        "[program {index}]\nid\t{n:016x}\ntitle_id\t{:016x}\nname\tFixture {n}\r\nprogram_id\t0x{n:x}\nmodules\tmain  test{n} sdk\nfps_target\t{n}\nbuild_module\titem{n}\tmain sdk\ndisplay_version\titem{n}\tv{n}\nupscaler_keys\tkey{n}\nargs\t--demo\n",
        n + 123
    )
}

fn main() {
    let dir = PathBuf::from(env::args_os().nth(1).unwrap());
    let cdir = CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
    let primary = dir.join("game_profile.tsv");
    let alias = dir.join("profile.tsv");
    let extra = dir.join("alternate.tsv");
    let file = CString::new(extra.as_os_str().as_encoded_bytes()).unwrap();
    unsafe {
        let mut a = MaybeUninit::uninit();
        let mut b = MaybeUninit::uninit();
        native::dm_game_default_fill(a.as_mut_ptr());
        ref_dm_game_default_fill(b.as_mut_ptr());
        compare(a.as_ptr(), b.as_ptr());
        let mut replace = a.assume_init();
        replace.program = 6;
        replace.title_id = c"".as_ptr();
        for i in 0..200 {
            check(); // discovery without a module directory starts with defaults.
            let body = match i % 3 {
                0 => section(0, i),
                1 => section(2, i) + &section(0, i),
                _ => section(1, i) + &section(0, i) + &section(2, i),
            };
            fs::write(&alias, body.trim_end()).unwrap();
            if i % 2 == 0 {
                fs::write(&primary, section(0, i + 1) + &section(2, i + 1)).unwrap();
            }
            assert_eq!(
                native::dm_game_init(cdir.as_ptr()),
                ref_dm_game_init(cdir.as_ptr())
            );
            check();
            native::dm_game_set_override(&replace);
            ref_dm_game_set_override(&replace);
            check();
            fs::write(&extra, section(2, i + 2) + &section(0, i + 2)).unwrap();
            assert_eq!(
                native::dm_game_load_file(file.as_ptr()),
                ref_dm_game_load_file(file.as_ptr())
            );
            check();
            native::dm_game_set_override(ptr::null());
            ref_dm_game_set_override(ptr::null());
            check();
            assert_eq!((*native::dm_game_cur()).program, 2);
            let previous = native::dm_game_cur();
            let bad = [
                "unknown\t0",
                "[program 0]",
                "mem_alias\t-1",
                "nvn_api_major\tbad",
            ][i % 4];
            fs::write(&extra, section(0, i) + bad).unwrap();
            assert_eq!(native::dm_game_load_file(file.as_ptr()), 0);
            assert_eq!(ref_dm_game_load_file(file.as_ptr()), 0);
            assert_eq!(native::dm_game_cur(), previous);
            check();
            native::dm_game_teardown();
            ref_dm_game_teardown();
            if i % 2 == 0 {
                fs::remove_file(&primary).unwrap();
            }
        }
        // Hardened loader rejects embedded NUL and large or non-regular files.
        fs::write(&extra, section(0, 1) + "\0trailing").unwrap();
        assert_eq!(native::dm_game_load_file(file.as_ptr()), 0);
        fs::File::create(&extra)
            .unwrap()
            .set_len((16 << 20) + 1)
            .unwrap();
        assert_eq!(native::dm_game_load_file(file.as_ptr()), 0);
        assert_eq!(native::dm_game_load_file(cdir.as_ptr()), 0);
    }
    println!("Game profile: 200 paired discovery, override, reload and teardown cycles passed");
}
