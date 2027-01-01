// SPDX-License-Identifier: MIT
//! Exercise both actual Mach-O service tables. Each invocation owns one
//! process, one synthetic working directory and a single thread.
#![cfg_attr(fs_asan, feature(sanitize))]

#[path = "../bigstack.rs"]
mod bigstack;
#[path = "../control_path.rs"]
mod control_path;
#[path = "../force.rs"]
mod force;
#[path = "../fs.rs"]
mod host;
#[path = "../romfs.rs"]
mod romfs;

mod game_profile {
    #[repr(C)]
    pub struct Game {
        _head: [u64; 4],
        pub program_id: u64,
    }
    const _: () = assert!(std::mem::offset_of!(Game, program_id) == 32);
    unsafe extern "C" {
        pub fn dm_game_cur() -> *const Game;
    }
}

use std::{
    env,
    ffi::{CStr, CString, c_char, c_void},
    fs::{self, File},
    io::{BufRead, BufReader},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt, symlink},
    },
    path::Path,
    ptr::{null, null_mut},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
};

type Text = *const c_char;
type Buf = *mut c_void;
type Input = *const c_void;
type Lookup = unsafe extern "C" fn(Text) -> Buf;
const FAIL: u32 = 0x2a2;
const NOT_FOUND: u32 = 0x202;
const EXISTS: u32 = 0x402;
const MOUNT_EXISTS: u32 = 0x7802;
const NO_TARGET: u32 = 0x7d402;
const READ: i32 = 1;
const WRITE: i32 = 2;
const UID0: u64 = 0x78626c0000000001;
const UID1: u64 = 0x53574e4154495645;
const ENOSPC: i32 = 28;

#[repr(C)]
struct Registration {
    name: Text,
    handler: Input,
    reason: Text,
    alias: Text,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DirEntry {
    name: [u8; 0x301],
    padding: [u8; 3],
    kind: i8,
    reserved: [u8; 3],
    size: i64,
}
const _: () = assert!(size_of::<DirEntry>() == 0x310);

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        seg: Text,
        section: Text,
        size: *mut usize,
    ) -> *const Registration;
    static feo_fs_services: [Registration; 77];
    static mut g_is_arm32: i32;
    static mut t_guest_sym: Option<Lookup>;
    static mut g_nfail: i32;
    static mut g_lasterr: i32;

    fn dm_game_app_title_id() -> Text;
    fn dm_system_dir(buf: *mut c_char, n: usize) -> Text;
    fn reference_system_dir(buf: *mut c_char, n: usize) -> Text;
    fn dm_save_title() -> Text;
    fn reference_save_title() -> Text;
    fn dm_fs_commit_count() -> u64;
    fn reference_commit_count() -> u64;
    fn dm_fs_snapshot_committed(save: Text, snap: Text) -> i32;
    fn reference_snapshot(save: Text, snap: Text) -> i32;
    fn dm_fs_teardown();
    fn reference_teardown();

    fn clonefile(src: Text, dst: Text, flags: u32) -> i32;
    fn __error() -> *mut i32;
    fn setxattr(p: Text, key: Text, value: Input, size: usize, pos: u32, flags: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn flock(fd: i32, operation: i32) -> i32;
}

// In-process account and notification doubles for the two selected users.
#[unsafe(no_mangle)]
static mut g_flag: [i32; 6] = [0; 6];
#[unsafe(no_mangle)]
static mut g_t0_ns: u64 = 0;
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_account_preselected_user() -> i32 {
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_account_user(uid: Input) -> i32 {
    if uid.is_null() {
        return -1;
    }
    let [low, high] = unsafe { uid.cast::<[u64; 2]>().read_unaligned() };
    if high == UID1 && (UID0..=UID0 + 1).contains(&low) {
        (low - UID0) as i32
    } else {
        -1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_account_save_dir(
    out: *mut c_char,
    cap: usize,
    base: Text,
    user: i32,
) -> i32 {
    let mut name = unsafe { CStr::from_ptr(base) }.to_bytes().to_vec();
    while name.len() > 1 && name.last() == Some(&b'/') {
        name.pop();
    }
    if user != 0 {
        name.extend(format!("_user{}", user + 1).bytes());
    }
    name.push(0);
    let n = cap.min(name.len());
    if n > 0 {
        unsafe {
            std::ptr::copy_nonoverlapping(name.as_ptr(), out.cast(), n);
            *out.add(n - 1) = 0;
        }
    }
    if name.len() > cap { -1 } else { 0 }
}
static SYNCS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static DISCARDED: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
extern "C" fn save_store_acquire(_: Text) -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn save_sync_mount_user(_: Text, _: Text, _: i32, _: i32) -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn save_sync_committed_user(user: i32) {
    assert!((0..=1).contains(&user));
    SYNCS[user as usize].fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_snapshot_committed_unlocked(save: Text, snap: Text) -> i32 {
    unsafe {
        assert_eq!(CStr::from_ptr(save), c"primary");
        if CStr::from_ptr(snap) == c"fail" {
            *__error() = ENOSPC;
            return -1;
        }
        clonefile(save, snap, 0)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_discard_snapshot(snap: Text) {
    unsafe {
        assert_eq!(*__error(), ENOSPC);
        assert_eq!(CStr::from_ptr(snap), c"fail");
        DISCARDED.fetch_add(1, Relaxed);
        *__error() = 5;
    }
}

// Each ABI is paired with its pinned C identifier. Check the exact source
// order, symbol and reason before constructing any typed callback pointers.
macro_rules! services {
    ($($field:ident $method:ident ($($arg:ty),*) $(-> $result:ty)?;)*) => {
        struct Api {
            $($field: unsafe extern "C" fn($($arg),*) $(-> $result)?,)*
            system_dir: unsafe extern "C" fn(*mut c_char, usize) -> Text,
            count: unsafe extern "C" fn() -> u64,
            snapshot: unsafe extern "C" fn(Text, Text) -> i32,
            teardown: unsafe extern "C" fn(),
        }

        impl Api {
            fn load(candidate: bool, source: &str) -> Self {
                let handlers = registrations(candidate, source, [$(stringify!($method)),*]);
                let mut next = handlers.into_iter();
                // SAFETY: The signatures below mirror the pinned definitions.
                // registrations checks their identities and table positions.
                let api = unsafe {
                    Self {
                        $($field: std::mem::transmute::<
                            Input, unsafe extern "C" fn($($arg),*) $(-> $result)?
                        >(next.next().unwrap()),)*
                        system_dir: if candidate { dm_system_dir } else { reference_system_dir },
                        count: if candidate { dm_fs_commit_count } else { reference_commit_count },
                        snapshot: if candidate { dm_fs_snapshot_committed } else { reference_snapshot },
                        teardown: if candidate { dm_fs_teardown } else { reference_teardown },
                    }
                };
                assert!(next.next().is_none());
                api
            }
        }
    };
}

fn registrations(candidate: bool, source: &str, expected: [&str; 77]) -> [Input; 77] {
    let mut size = 0;
    // SAFETY: Only these two 77-entry tables are linked into swforce.
    // The loader exposes immutable records and NUL-terminated strings.
    unsafe {
        let section = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        );
        assert!(!section.is_null() && section.is_aligned());
        assert_eq!(size, 2 * size_of::<[Registration; 77]>());
        let rust = &feo_fs_services;
        let reference = if section == rust.as_ptr() {
            section.add(77)
        } else {
            assert_eq!(section.add(77), rust.as_ptr());
            section
        };
        let mut lines = source.lines().filter(|line| line.starts_with("HLE_FORCE("));
        let table = std::array::from_fn(|i| {
            let declaration = lines.next().unwrap();
            let symbol = declaration.split('"').nth(1).unwrap();
            let method = declaration
                .split(", h_fs_")
                .nth(1)
                .unwrap()
                .split(',')
                .next()
                .unwrap();
            assert_eq!(method, expected[i]);
            let r = &rust[i];
            let c = &*reference.add(i);
            for entry in [r, c] {
                assert!(entry.alias.is_null() && !entry.handler.is_null());
                assert!(!entry.name.is_null() && !entry.reason.is_null());
                assert_eq!(CStr::from_ptr(entry.name).to_bytes(), symbol.as_bytes());
            }
            assert_eq!(CStr::from_ptr(c.reason), CStr::from_ptr(r.reason));
            if candidate { r.handler } else { c.handler }
        });
        assert!(lines.next().is_none());
        table
    }
}

services! {
    query_rom QueryRomCache(*mut usize) -> u32;
    mount_rom MountRom(Text, Buf, usize) -> u32;
    query_aoc QueryAocCache(*mut usize, i32) -> u32;
    mount_aoc MountAoc(Text, i32, Buf, usize) -> u32;
    query_system QuerySysDataCache(*mut usize, u64) -> u32;
    mount_system MountSysData(Text, u64, Buf, usize) -> u32;
    mounted IsMounted(Text) -> i32;
    path_mounted IsPathMounted(Text) -> i32;
    path_max GetPathLengthMax(*mut u64, Text) -> u32;
    entry_max GetEntryNameLengthMax(*mut u64, Text) -> u32;
    utf_path_max GetUtf16PathLengthMax(*mut u8, *mut u64, Text) -> u32;
    utf_entry_max GetUtf16EntryNameLengthMax(*mut u8, *mut u64, Text) -> u32;
    mount_temp MountTemp(Text) -> u32;
    mount_sd MountSdCard(Text) -> u32;
    mount_sd_debug MountSdCardDebug(Text) -> u32;
    sd_inserted IsSdCardInserted() -> i32;
    open_cache_list OpenCacheList(*mut u64) -> u32;
    read_cache_list ReadCacheList(*mut i32, Buf, u64, i32) -> u32;
    close_cache_list CloseCacheList(u64);
    create_cache CreateCache(i32, i64, i64) -> u32;
    mount_cache MountCache(Text, i32) -> u32;
    delete_cache DeleteCache(i32) -> u32;
    mount_cache0 MountCache0(Text) -> u32;
    save_size SaveSize(*mut i64, *mut i64, Input) -> u32;
    save_max SaveSizeMax(*mut i64, *mut i64) -> u32;
    cache_max CacheMax(*mut i32, *mut i64) -> u32;
    cache_size CacheSize(*mut i64, *mut i64, i32) -> u32;
    free_space FreeSpace(*mut i64, Text) -> u32;
    extend_save ExtendSave(Input, i64, i64) -> u32;
    ensure_save EnsureSave(Input) -> u32;
    save_existing SaveExisting(u64, Input) -> i32;
    save_exists SaveExists(Input) -> i32;
    save_ro MountSaveRO(Text, u64, Input) -> u32;
    mount_save MountSave(Text, Input) -> u32;
    mount_device MountDeviceSave(Text) -> u32;
    device_size DeviceSaveSize(*mut i64, *mut i64) -> u32;
    extend_device ExtendDeviceSave(i64, i64) -> u32;
    restore_flag RestoreFlag(*mut u8, Text) -> u32;
    commit Commit(Text) -> u32;
    commit_list CommitList(*const Text, i32) -> u32;
    commit_opt CommitOpt(Text, Input) -> u32;
    commit_save CommitSaveData(Text) -> u32;
    unmount Unmount(Text);
    open OpenFile(*mut u64, Text, i32) -> u32;
    read ReadFile(*mut usize, u64, i64, Buf, usize) -> u32;
    write WriteFile(u64, i64, Input, usize, Input) -> u32;
    size GetFileSize(*mut i64, u64) -> u32;
    resize SetFileSize(u64, i64) -> u32;
    flush FlushFile(u64) -> u32;
    close CloseFile(u64);
    mode GetFileOpenMode(u64) -> i32;
    create CreateFile(Text, i64) -> u32;
    delete DeleteFile(Text) -> u32;
    mkdir CreateDirectory(Text) -> u32;
    delete_tree DeleteDirRec(Text) -> u32;
    clean CleanDirRec(Text) -> u32;
    enable_cache EnableGlobalCache(Buf, usize);
    enable_file_cache EnableFileCache(Text, Buf, usize) -> u32;
    disable_file_cache DisableFileCache(Text);
    disable_cache DisableGlobalCache();
    rmdir DeleteDir(Text) -> u32;
    rename RenameFile(Text, Text) -> u32;
    rename_dir RenameDir(Text, Text) -> u32;
    kind GetEntryType(*mut i32, Text) -> u32;
    open_dir OpenDirectory(*mut u64, Text, i32) -> u32;
    read_dir ReadDirectory(*mut i64, *mut DirEntry, u64, i64) -> u32;
    close_dir CloseDirectory(u64);
    mount_rom1 MountRom1(Text) -> u32;
    mount_rom_idx MountRomIdx(Text, i32, Buf, usize) -> u32;
    query_rom_idx QueryRomCacheIdx(*mut usize, i32) -> u32;
    read_exact ReadFileExact(u64, i64, Buf, usize) -> u32;
    read_opt ReadFileOpt(*mut usize, u64, i64, Buf, usize, Input) -> u32;
    read_exact_opt ReadFileExactOpt(u64, i64, Buf, usize, Input) -> u32;
    dir_count DirCount(*mut i64, u64) -> u32;
    priority SetPrio(i32);
    log_mask AccessLogMask(u32) -> u32;
    log AccessLog() -> u32;
}

static API: OnceLock<Api> = OnceLock::new();

// Check the Clang layouts from the same compilation as the linked reference.
// Game is an opaque prefix. Only program_id is accessed by the Rust host.
fn check_layouts(layout: &str) {
    use std::mem::offset_of;
    let check = |record: &str, size: Option<usize>, fields: &[(&str, usize)]| {
        let marker = format!("0 | {record}");
        let mut lines = layout.lines().skip_while(|line| line.trim() != marker);
        assert!(lines.next().is_some(), "missing layout for {record}");
        let rows: Vec<_> = lines
            .map_while(|line| line.split_once('|'))
            .map(|(offset, definition)| (offset.trim(), definition.trim()))
            .collect();
        for &(field, offset) in fields {
            let row = rows
                .iter()
                .find(|(_, def)| def.split_whitespace().last() == Some(field));
            assert_eq!(
                row.map(|(at, _)| at.parse::<usize>().unwrap()),
                Some(offset),
                "{record}.{field}"
            );
        }
        if let Some(bytes) = size {
            assert!(
                rows.last()
                    .unwrap()
                    .1
                    .starts_with(&format!("[sizeof={bytes},")),
                "size of {record}"
            );
        }
    };
    check(
        "dm_game_t",
        None,
        &[("program_id", offset_of!(game_profile::Game, program_id))],
    );
    check("struct stat", Some(144), &[("st_size", 96)]);
    check("struct dm_flags", Some(size_of::<[i32; 6]>()), &[("fs", 8)]);
    check(
        "DirectoryEntry",
        Some(size_of::<DirEntry>()),
        &[
            ("name", offset_of!(DirEntry, name)),
            ("type", offset_of!(DirEntry, kind)),
            ("size", offset_of!(DirEntry, size)),
        ],
    );
    check(
        "hle_force_ent",
        Some(size_of::<Registration>()),
        &[
            ("name", offset_of!(Registration, name)),
            ("fn", offset_of!(Registration, handler)),
            ("why", offset_of!(Registration, reason)),
            ("to", offset_of!(Registration, alias)),
        ],
    );
}

fn main() {
    let mut args = env::args().skip(1);
    let side = args.next().unwrap().parse::<u8>().unwrap();
    let area = args.next().unwrap().parse::<u8>().unwrap();
    assert!(side <= 1 && area <= 8);
    let candidate = side == 1;
    let source = fs::read_to_string(args.next().unwrap()).unwrap();
    check_layouts(&fs::read_to_string(args.next().unwrap()).unwrap());
    let api = API.get_or_init(|| Api::load(candidate, &source));
    let title = if candidate {
        dm_save_title
    } else {
        reference_save_title
    };
    unsafe {
        assert_eq!(
            CStr::from_ptr(title()),
            CStr::from_ptr(dm_game_app_title_id())
        );
    }
    if area >= 7 {
        assert!(candidate);
        unsafe {
            g_is_arm32 = i32::from(area == 8);
        }
        ownership(api, area == 8);
    } else {
        let cases: [fn(&Api); 7] = [mounts, dirs, file_io, archive, storage, paths, commit];
        cases[area as usize](api);
        unsafe {
            (api.teardown)();
        }
    }
    unsafe {
        (api.teardown)();
    }
}

fn put(path: impl AsRef<Path>, data: impl AsRef<[u8]>) {
    fs::write(path, data).unwrap();
}
fn mkdir(path: impl AsRef<Path>, mode: u32) {
    fs::DirBuilder::new().mode(mode).create(path).unwrap();
}
fn set(name: &str, value: &str) {
    unsafe {
        env::set_var(name, value);
    }
}
fn unset(name: &str) {
    unsafe {
        env::remove_var(name);
    }
}
fn guest_name(path: &CStr, name: &[u8]) {
    assert_eq!(
        unsafe {
            setxattr(
                path.as_ptr(),
                c"org.d2rmobile.guest-name".as_ptr(),
                name.as_ptr().cast(),
                name.len(),
                0,
                1,
            )
        },
        0
    );
}
fn text(name: impl Into<Vec<u8>>) -> CString {
    CString::new(name).unwrap()
}
fn is_file(api: &Api, path: &CStr) {
    let mut kind = -1;
    assert_eq!(unsafe { (api.kind)(&mut kind, path.as_ptr()) }, 0);
    assert_eq!(kind, 1);
}
fn absent(api: &Api, path: &CStr) {
    let mut kind = -1;
    assert_eq!(unsafe { (api.kind)(&mut kind, path.as_ptr()) }, NOT_FOUND);
    assert_eq!(kind, -1);
}

// Minimal SDK-only RAM disk. The mount query must tolerate host re-entry.
static ASKED: AtomicUsize = AtomicUsize::new(0);
static OPENED: AtomicUsize = AtomicUsize::new(0);
static CLOSED: AtomicUsize = AtomicUsize::new(0);
static RAM: AtomicBool = AtomicBool::new(false);
static NO_CLOSE: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn sdk_mounted(name: Text) -> i32 {
    unsafe {
        assert_eq!((API.get().unwrap().mounted)(c"msrom".as_ptr()), 1);
        ASKED.fetch_add(1, Relaxed);
        i32::from(RAM.load(Relaxed) && CStr::from_ptr(name) == c"msram")
    }
}
unsafe extern "C" fn sdk_unmount(name: Text) {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"msram");
    assert!(RAM.swap(false, Relaxed));
}
unsafe extern "C" fn sdk_open(out: *mut u64, path: Text, mode: i32) -> u32 {
    if unsafe { CStr::from_ptr(path) } != c"msram:/ok" || mode != 1 {
        return NOT_FOUND;
    }
    unsafe {
        *out = 0x7100000000 + 16 * (OPENED.fetch_add(1, Relaxed) as u64 + 1);
    }
    0
}
extern "C" fn sdk_close(h: u64) {
    assert!(h > 0x7100000000 && h & 15 == 0);
    CLOSED.fetch_add(1, Relaxed);
}
extern "C" fn sdk_mode(h: u64) -> i32 {
    (h >> 4) as i32 & 3
}
unsafe extern "C" fn sdk_lookup(name: Text) -> Buf {
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"_ZN2nn2fs9IsMountedEPKc" => sdk_mounted as Buf,
        b"_ZN2nn2fs7UnmountEPKc" => sdk_unmount as Buf,
        b"_ZN2nn2fs8OpenFileEPNS0_10FileHandleEPKci" => sdk_open as Buf,
        b"_ZN2nn2fs9CloseFileENS0_10FileHandleE" if !NO_CLOSE.load(Relaxed) => sdk_close as Buf,
        b"_ZN2nn2fs15GetFileOpenModeENS0_10FileHandleE" => sdk_mode as Buf,
        _ => null_mut(),
    }
}

fn image_header(offset: usize, bytes: usize, count: usize) -> Vec<u8> {
    let mut out = b"DMROMFS1".to_vec();
    for n in [offset, bytes, count] {
        out.extend((n as u64).to_le_bytes());
    }
    out
}
fn entry(out: &mut Vec<u8>, start: usize, len: usize, name: usize, width: usize, file: bool) {
    out.extend((start as u64).to_le_bytes());
    out.extend((len as u64).to_le_bytes());
    out.extend((name as u32).to_le_bytes());
    out.extend((width as u16).to_le_bytes());
    out.extend([u8::from(file), 0]);
}
fn media_image(path: &str, n: usize) {
    let mut data = image_header(32, 24 + n * 28, n + 1);
    entry(&mut data, 1, n, 0, 0, false);
    for i in 0..n {
        entry(&mut data, 32, 0, i * 4, 4, true);
    }
    for i in 0..n {
        data.extend(format!("{i:04}").bytes());
    }
    put(path, data);
}

fn mounts(a: &Api) {
    let mut buf = [0; 80];
    let mut long = [0; 1152];
    let root = "b".repeat(1099);
    mkdir("ms", 0o755);
    set("DM_ROOT", "ms");
    unset("DM_SYSTEM_DIR");
    // Each size argument describes a live output buffer or an intentional
    // null cache, as required by the pinned mount and limit signatures.
    unsafe {
        assert_eq!((a.system_dir)(buf.as_mut_ptr(), buf.len()), buf.as_ptr());
        assert_eq!(CStr::from_ptr(buf.as_ptr()), c"ms/run/platform/system");
        assert_eq!((a.system_dir)(buf.as_mut_ptr(), 4), buf.as_ptr());
        assert_eq!(CStr::from_ptr(buf.as_ptr()), c"ms/");
        set("DM_ROOT", &root);
        assert_eq!((a.system_dir)(long.as_mut_ptr(), long.len()), long.as_ptr());
        assert_eq!(
            CStr::from_ptr(long.as_ptr().add(root.len())),
            c"/run/platform/system"
        );
        set("DM_ROOT", "ms");
        set("DM_SYSTEM_DIR", "ms");
        assert_eq!(CStr::from_ptr((a.system_dir)(buf.as_mut_ptr(), 1)), c"ms");
        let mut limit = 0;
        for query in [a.path_max, a.entry_max] {
            assert_eq!(query(&mut limit, null()), 0);
            assert_eq!(limit, 768);
        }
        for query in [a.utf_path_max, a.utf_entry_max] {
            let mut limited = 1;
            assert_eq!(query(&mut limited, &mut limit, null()), 0);
            assert_eq!((limited, limit), (0, 768));
        }
        let (mut size, mut packed, mut sys) = (0, 0, 0);
        assert_eq!((a.query_rom)(&mut size), 0);
        assert_eq!(size, 4096);
        assert_eq!((a.path_mounted)(null()), 0);
        assert_eq!((a.mounted)(null()), 0);
        (a.unmount)(null());
        for dir in [
            "romfs",
            "other",
            "extra",
            "romfs_programs",
            "sysdata",
            "aoc",
            "aoc/8",
        ] {
            mkdir(format!("ms/{dir}"), 0o755);
        }
        for file in [
            "romfs/base",
            "extra/overlay",
            "other/sibling",
            "aoc/9.img",
            "aoc/8/.dm-case-1",
        ] {
            put(format!("ms/{file}"), []);
        }
        guest_name(c"ms/aoc/8/.dm-case-1", b"ABC");
        symlink("../aoc/8", "ms/sysdata/0000000000000abc").unwrap();
        symlink(".", "ms/aoc/8/link").unwrap();
        set("DM_AOC_DIR", "ms/aoc");
        set("DM_AOC_OVERLAY_8", "ms/extra");
        set("DM_ROMFS", "ms/romfs///");
        set("DM_ROMFS_OVERLAY", "ms/extra");
        set("DM_TEMP", "ms/tmp");
        set("DM_SDCARD", "ms/nested/sd///");
        set("DM_PROGRAMS", "ms/programs.tsv");
        unset("DM_ROMFS_PROGRAMS");
        media_image("ms/romfs_programs/1.img", 2);
        assert_eq!((a.mount_rom1)(c"msrom".as_ptr()), 0);
        assert_eq!((a.mount_temp)(c"mstmp".as_ptr()), 0);
        (a.unmount)(c"msrom".as_ptr());
        assert_eq!((a.mounted)(c"msrom".as_ptr()), 1);
        assert_eq!((a.path_mounted)(c"msrom:/base".as_ptr()), 1);
        assert_eq!((a.sd_inserted)(), 1);
        assert_eq!((a.mount_sd)(null()), FAIL);
        assert_eq!((a.mount_sd)(c"".as_ptr()), FAIL);
        for index in [9, -1] {
            assert_eq!((a.query_aoc)(&mut size, index), 0);
            assert_eq!(size, 4096);
        }
        assert_eq!(
            (a.mount_rom_idx)(c"mscurrent".as_ptr(), 0, null_mut(), 0),
            0
        );
        assert_eq!(
            (a.mount_rom_idx)(c"msnegative".as_ptr(), -1, null_mut(), 0),
            0
        );
        assert_eq!((a.query_aoc)(&mut size, 8), 0);
        assert_eq!(size, 120);
        assert_eq!((a.query_system)(&mut size, 1), 0);
        assert_eq!(size, 4096);
        assert_eq!(
            (a.mount_system)(c"msno".as_ptr(), 1, null_mut(), 0),
            NO_TARGET
        );
        assert_eq!((a.mount_system)(c"mssys".as_ptr(), 0xabc, null_mut(), 0), 0);
        assert_eq!((a.mount_aoc)(c"msdlc".as_ptr(), 8, null_mut(), 0), 0);
        assert_eq!(
            (a.mount_aoc)(c"msno".as_ptr(), 99, null_mut(), 0),
            NO_TARGET
        );
        assert_eq!((a.mount_rom_idx)(c"msone".as_ptr(), 1, null_mut(), 0), 0);
        for path in [
            c"msone:/0000",
            c"mscurrent:/overlay",
            c"msnegative:/overlay",
            c"msdlc:/overlay",
        ] {
            is_file(a, path);
        }
        (a.unmount)(c"msdlc".as_ptr());
        assert_eq!((a.mounted)(c"msdlc".as_ptr()), 0);
        for i in 0..216usize {
            let width = 1 + i % 53;
            let path = format!("ms/aoc/8/{i:03}{i:0width$}");
            if i.is_multiple_of(3) {
                mkdir(path, 0o755);
            } else {
                put(path, []);
            }
            media_image("ms/aoc/7.img", i);
            assert_eq!((a.query_rom_idx)(&mut size, i as i32), 0);
            assert_eq!(size, 4096);
            assert_eq!((a.query_aoc)(&mut size, 8), 0);
            assert_eq!((a.query_aoc)(&mut packed, 7), 0);
            assert_eq!((a.query_system)(&mut sys, 0xabc), 0);
            assert_eq!(sys, size);
            println!("media {i} {size} {packed}");
            let name = text(format!("mssd{i}"));
            let mount = if i & 1 == 1 {
                a.mount_sd
            } else {
                a.mount_sd_debug
            };
            assert_eq!(mount(name.as_ptr()), 0);
            assert_eq!((a.mounted)(name.as_ptr()), 1);
            (a.unmount)(name.as_ptr());
            assert_eq!((a.mounted)(name.as_ptr()), 0);
            // Invalid row, first matching row, then a duplicate.
            let index = i + 32;
            let (folder, label, check) = if i & 1 == 1 {
                ("ms/other", c"mssib", c"mssib:/sibling")
            } else {
                ("", c"msfallback", c"msfallback:/overlay")
            };
            put(
                "ms/programs.tsv",
                format!(
                    "{index}x\tDM_ROMFS=ms/romfs\n{index:05}\tX=1\tDM_ROMFS={folder}\r\n{index}\tDM_ROMFS=ms/other\n"
                ),
            );
            assert_eq!(
                (a.mount_rom_idx)(label.as_ptr(), index as i32, null_mut(), 0),
                0
            );
            is_file(a, check);
        }
        set("DM_ROMFS_PROGRAMS", "ms/aoc");
        assert_eq!((a.mount_rom_idx)(c"msimage".as_ptr(), 7, null_mut(), 0), 0);
        is_file(a, c"msimage:/0214");
        unset("DM_ROMFS_PROGRAMS");
        for value in [root.as_str(), "ms/romfs/base", "ms/romfs/base/child", ""] {
            set("DM_SDCARD", value);
            assert_eq!((a.mount_sd)(c"msbad".as_ptr()), FAIL);
        }
    }
    ram_disk(a);
    for name in [
        "DM_ROOT",
        "DM_TEMP",
        "DM_SYSTEM_DIR",
        "DM_PROGRAMS",
        "DM_ROMFS",
        "DM_ROMFS_OVERLAY",
        "DM_SDCARD",
        "DM_AOC_DIR",
        "DM_AOC_OVERLAY_8",
    ] {
        unset(name);
    }
}

fn ram_disk(a: &Api) {
    // The lookup hook and counters belong to this process's only thread.
    unsafe {
        let previous = t_guest_sym;
        t_guest_sym = Some(sdk_lookup);
        RAM.store(true, Relaxed);
        assert_eq!((a.mounted)(c"msrom".as_ptr()), 1);
        assert_eq!((a.path_mounted)(c"msrom:/x".as_ptr()), 1);
        assert_eq!(ASKED.load(Relaxed), 0);
        assert_eq!((a.path_mounted)(c"msram:/x".as_ptr()), 1);
        assert_eq!((a.path_mounted)(c"msram".as_ptr()), 0);
        assert_eq!(ASKED.load(Relaxed), 1);
        for (len, total) in [(48, 1), (47, 2)] {
            let name = text(format!("{}:/", "a".repeat(len)));
            assert_eq!((a.path_mounted)(name.as_ptr()), 0);
            assert_eq!(ASKED.load(Relaxed), total);
        }
        let mut handles = [0; 256];
        let mut extra = 0;
        assert_eq!(
            (a.open)(&mut extra, c"msram:/missing".as_ptr(), 1),
            NOT_FOUND
        );
        for h in &mut handles {
            assert_eq!((a.open)(h, c"msram:/ok".as_ptr(), 1), 0);
            assert_eq!((a.mode)(*h), sdk_mode(*h));
        }
        for i in 0..216 {
            NO_CLOSE.store(i & 1 == 1, Relaxed);
            assert_eq!((a.open)(&mut extra, c"msram:/ok".as_ptr(), 1), FAIL);
            assert_eq!(extra, 0);
            NO_CLOSE.store(false, Relaxed);
            let handle = &mut handles[i * 107 % 256];
            (a.close)(*handle);
            assert_eq!((a.open)(handle, c"msram:/ok".as_ptr(), 1), 0);
            assert_eq!((a.mode)(*handle), sdk_mode(*handle));
        }
        for h in handles {
            (a.close)(h);
        }
        let (closed, opened) = (CLOSED.load(Relaxed), OPENED.load(Relaxed));
        assert_eq!(closed, opened - 108);
        (a.unmount)(c"msrom".as_ptr());
        assert!(RAM.load(Relaxed));
        (a.unmount)(c"msram".as_ptr());
        (a.unmount)(c"msram".as_ptr());
        assert!(!RAM.load(Relaxed));
        assert_eq!((a.mounted)(c"msram".as_ptr()), 0);
        t_guest_sym = previous;
        println!("sdk {opened} {closed} {}", ASKED.load(Relaxed));
    }
}

static SDK_DIR: AtomicU64 = AtomicU64::new(0);
static SDK_CLOSED: AtomicUsize = AtomicUsize::new(0);
static MISSING: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn dir_mounted(name: Text) -> i32 {
    i32::from(unsafe { CStr::from_ptr(name) } == c"dvirt")
}
unsafe extern "C" fn dir_open(out: *mut u64, path: Text, mode: i32) -> u32 {
    if unsafe { CStr::from_ptr(path) } != c"dvirt:/ok" {
        return NOT_FOUND;
    }
    let h = 0x7000000000 + mode as u64 * 16;
    SDK_DIR.store(h, Relaxed);
    unsafe {
        *out = h;
    }
    0
}
unsafe extern "C" fn dir_count(out: *mut i64, h: u64) -> u32 {
    assert_eq!(h, SDK_DIR.load(Relaxed));
    unsafe {
        *out = ((h >> 4) & 255) as i64;
    }
    0
}
unsafe extern "C" fn dir_read(out: *mut i64, entry: *mut DirEntry, h: u64, max: i64) -> u32 {
    assert_eq!(h, SDK_DIR.load(Relaxed));
    assert!(max > 0);
    let mut row = DirEntry::filled(0);
    row.name[..7].copy_from_slice(b"virtual");
    row.kind = 1;
    row.size = max;
    unsafe {
        *out = 1;
        entry.write(row);
    }
    0
}
extern "C" fn dir_close(h: u64) {
    assert_eq!(h, SDK_DIR.load(Relaxed));
    SDK_CLOSED.fetch_add(1, Relaxed);
}
unsafe extern "C" fn dir_lookup(name: Text) -> Buf {
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"_ZN2nn2fs9IsMountedEPKc" => dir_mounted as Buf,
        b"_ZN2nn2fs13OpenDirectoryEPNS0_15DirectoryHandleEPKci" => dir_open as Buf,
        b"_ZN2nn2fs14CloseDirectoryENS0_15DirectoryHandleE" => dir_close as Buf,
        _ if MISSING.load(Relaxed) => null_mut(),
        b"_ZN2nn2fs22GetDirectoryEntryCountEPlNS0_15DirectoryHandleE" => dir_count as Buf,
        b"_ZN2nn2fs13ReadDirectoryEPlPNS0_14DirectoryEntryENS0_15DirectoryHandleEl" => {
            dir_read as Buf
        }
        _ => null_mut(),
    }
}

impl DirEntry {
    fn filled(b: u8) -> Self {
        Self {
            name: [b; 769],
            padding: [b; 3],
            kind: b as i8,
            reserved: [b; 3],
            size: i64::from_ne_bytes([b; 8]),
        }
    }
    fn name(&self) -> &str {
        CStr::from_bytes_until_nul(&self.name)
            .unwrap()
            .to_str()
            .unwrap()
    }
}

fn virtual_dirs(a: &Api) {
    let mut rows = [DirEntry::filled(0); 4];
    let mut h = 0;
    unsafe {
        let previous = t_guest_sym;
        t_guest_sym = Some(dir_lookup);
        assert_eq!((a.open_dir)(&mut h, c"dvirt:/bad".as_ptr(), 1), NOT_FOUND);
        assert_eq!(h, 0);
        for i in 0..256 {
            let mut n = -1;
            let page = 1 + i64::from(i % 4);
            assert_eq!((a.open_dir)(&mut h, c"dvirt:/ok".as_ptr(), i), 0);
            assert_eq!(h, SDK_DIR.load(Relaxed));
            if i == 100 {
                MISSING.store(true, Relaxed);
                assert_eq!((a.dir_count)(&mut n, h), FAIL);
                assert_eq!(n, -1);
                assert_eq!((a.read_dir)(&mut n, rows.as_mut_ptr(), h, page), FAIL);
                assert_eq!(n, -1);
                MISSING.store(false, Relaxed);
            }
            assert_eq!((a.dir_count)(&mut n, h), 0);
            assert_eq!(n, i64::from(i));
            assert_eq!((a.read_dir)(&mut n, rows.as_mut_ptr(), h, page), 0);
            assert_eq!(n, 1);
            assert_eq!(rows[0].name(), "virtual");
            assert_eq!(rows[0].size, page);
            (a.close_dir)(h);
            assert_eq!(SDK_CLOSED.load(Relaxed), i as usize + 1);
        }
        t_guest_sym = previous;
    }
}

fn directory_image() {
    const FILES: usize = 48;
    const ENTRIES: usize = FILES + 6;
    let mut names = b"daaab".to_vec();
    let mut data = image_header(32 + FILES, 24 * ENTRIES + 5 + FILES * 3 + 768, ENTRIES);
    data.resize(32 + FILES, 0);
    entry(&mut data, 1, 1, 0, 0, false);
    entry(&mut data, 2, ENTRIES - 2, 0, 1, false);
    entry(&mut data, 32, 2, 1, 1, true);
    entry(&mut data, 32, 3, 2, 2, true);
    entry(&mut data, ENTRIES, 0, 4, 1, false);
    for i in 0..FILES {
        entry(&mut data, 32, i + 1, names.len(), 3, true);
        let name = format!("f{i:02}");
        assert_eq!(name.len(), 3);
        names.extend(name.bytes());
    }
    entry(&mut data, 32, 0, names.len(), 768, true);
    data.extend(names);
    data.extend([b'z'; 768]);
    put("dirs/test.img", data);
}

fn page_dirs(a: &Api, path: &str, mode: i32, page: i64) {
    let name = text(path);
    let (mut h, mut total, mut got, mut delivered) = (0, -1, -1, 0);
    // One canary-filled extra record follows the largest page. Explicit
    // padding fields make equality check every byte written by the host.
    let mut batch = [DirEntry::filled(0xa5); 20];
    unsafe {
        assert_eq!((a.open_dir)(&mut h, name.as_ptr(), mode), 0);
        assert!(h != 0 && h & 7 == 0);
        assert_eq!((a.dir_count)(&mut total, h), 0);
        assert!((0..128).contains(&total));
        print!("dir {path} {mode} {page} {total}");
        for max in [0, -1] {
            assert_eq!((a.read_dir)(&mut got, null_mut(), h, max), 0);
            assert_eq!(got, 0);
        }
        loop {
            batch.fill(DirEntry::filled(0xa5));
            assert_eq!((a.read_dir)(&mut got, batch.as_mut_ptr(), h, page), 0);
            assert!((0..=page).contains(&got));
            let mut current = -1;
            assert_eq!((a.dir_count)(&mut current, h), 0);
            assert_eq!(current, total);
            assert!(delivered + got <= total);
            print!(" |{got}");
            for row in &batch[..got as usize] {
                let file = row.name();
                assert!(!file.is_empty() && file.len() <= 768 && !file.starts_with(".dm-case-"));
                assert!(
                    (row.kind == 1 && mode & 2 != 0)
                        || (row.kind == 0 && mode & 1 != 0 && row.size == 0)
                );
                let mut clean = DirEntry::filled(0);
                clean.name[..file.len()].copy_from_slice(file.as_bytes());
                clean.kind = row.kind;
                clean.size = row.size;
                assert_eq!(*row, clean);
                if file == "f05" && path.starts_with("dm") {
                    assert_eq!(row.size, 7);
                }
                print!(" {file}/{}/{}", row.kind, row.size);
            }
            assert!(
                batch[got as usize..]
                    .iter()
                    .all(|r| *r == DirEntry::filled(0xa5))
            );
            delivered += got;
            if got == 0 {
                break;
            }
        }
        assert_eq!(delivered, total);
        assert_eq!((a.read_dir)(&mut got, batch.as_mut_ptr(), h, 1), 0);
        assert_eq!(got, 0);
        (a.close_dir)(h);
    }
    println!();
}

fn dirs(a: &Api) {
    virtual_dirs(a);
    for path in [
        "dirs",
        "dirs/base",
        "dirs/base/d",
        "dirs/base/d/b",
        "dirs/ov1",
        "dirs/ov1/d",
        "dirs/ov1/d/f03",
        "dirs/ov2",
        "dirs/ov2/d",
        "dirs/base/rename",
        "dirs/base/badx",
    ] {
        mkdir(path, 0o755);
    }
    put("dirs/base/d/a", "base");
    put("dirs/base/d/f05", "no");
    put("dirs/base/d/.dm-case-1", "case");
    guest_name(c"dirs/base/d/.dm-case-1", b"A");
    for (dest, name) in [("a", "link"), ("b", "other"), ("absent", "broken")] {
        symlink(dest, format!("dirs/base/d/{name}")).unwrap();
    }
    put("dirs/base/rename/live", "open");
    put("dirs/base/badx/.dm-case-99", "bad");
    guest_name(c"dirs/base/badx/.dm-case-99", &[b'x'; 769]);
    put("dirs/ov1/d/a", "override");
    put("dirs/ov1/d/b", "new file");
    put("dirs/ov1/d/f05", "winning");
    put("dirs/ov2/d/f05", "loser");
    put("dirs/ov2/d/extra", []);
    directory_image();
    for (i, label) in ["df", "di", "dmf", "dmi"].iter().enumerate() {
        set(
            "DM_ROMFS",
            if i & 1 == 1 {
                "dirs/test.img"
            } else {
                "dirs/base"
            },
        );
        if i & 2 != 0 {
            set("DM_ROMFS_OVERLAY", "dirs/ov1::dirs/ov2");
        } else {
            unset("DM_ROMFS_OVERLAY");
        }
        let mount = text(*label);
        assert_eq!(unsafe { (a.mount_rom)(mount.as_ptr(), null_mut(), 0) }, 0);
        for suffix in ["/d", "/tmp/../d", r"\d\..\d", "///./d//"] {
            let path = format!("{label}:{suffix}");
            for mode in 0..4 {
                for page in [1, 2, 7, 19] {
                    page_dirs(a, &path, mode, page);
                }
            }
        }
    }
    unset("DM_ROMFS_OVERLAY");
    unset("DM_ROMFS");
    unsafe {
        let mut h = 0xfeed;
        for path in [
            c"df:/../d",
            c"di:/d/a",
            c"df:/d/f05",
            c"dmi:/missing",
            c"dmf:/d/../..",
        ] {
            assert_eq!((a.open_dir)(&mut h, path.as_ptr(), 3), NOT_FOUND);
            assert_eq!(h, 0xfeed);
        }
        assert_eq!((a.open_dir)(&mut h, null(), 3), FAIL);
        assert_eq!(h, 0xfeed);
        let mut n = -1;
        assert_eq!((a.read_dir)(&mut n, null_mut(), 0, 1), FAIL);
        assert_eq!(n, 0);
        (a.close_dir)(0);
        let mut bad = DirEntry::filled(0xa5);
        assert_eq!((a.open_dir)(&mut h, c"df:/badx".as_ptr(), 3), 0);
        assert_eq!((a.read_dir)(&mut n, &mut bad, h, 1), FAIL);
        assert_eq!(n, 0);
        assert_eq!(bad, DirEntry::filled(0));
        (a.close_dir)(h);
        // A count reloads the old path. Reading uses the open descriptor.
        assert_eq!((a.open_dir)(&mut h, c"df:/rename".as_ptr(), 3), 0);
        fs::rename("dirs/base/rename", "dirs/base/moved").unwrap();
        n = -1;
        assert_eq!((a.dir_count)(&mut n, h), NOT_FOUND);
        assert_eq!(n, -1);
        let mut row = DirEntry::filled(0);
        assert_eq!((a.read_dir)(&mut n, &mut row, h, 1), 0);
        assert_eq!(n, 1);
        assert_eq!(row.size, 4);
        assert_eq!(row.name(), "live");
        (a.close_dir)(h);
    }
}

// Read each trace row immediately after its guest read. Ignore only the
// elapsed time prefix. The pointer, length and FNV-1a hash must all match.
fn check_log(log: &mut BufReader<File>, dst: &[u8], expected: &[u8], off: usize, n: usize) {
    let hash = expected[off..off + n]
        .iter()
        .fold(0xcbf29ce484222325_u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
    let mut line = String::new();
    let length = log.read_line(&mut line).unwrap();
    assert!((1..256).contains(&length));
    let (_, suffix) = line.split_once('\t').unwrap();
    assert_eq!(
        suffix,
        format!("io:/probe\t{off}\t{n}\t{:p}\t{hash:016x}\n", dst.as_ptr())
    );
}

fn file_io(a: &Api) {
    let old = env::var_os("DM_TEMP");
    mkdir("fs_io", 0o700);
    set("DM_FSLOG", "fs_io/reads.tsv");
    set("DM_FSLOG_HASH", "1");
    set("DM_TEMP", "fs_io");
    assert_eq!(unsafe { (a.mount_temp)(c"io".as_ptr()) }, 0);
    if let Some(value) = old {
        unsafe {
            env::set_var("DM_TEMP", value);
        }
    } else {
        unset("DM_TEMP");
    }
    let name = c"io:/probe".as_ptr();
    put("fs_io/probe", []);
    let mut log = None;
    let (mut h, mut got, mut len) = (0, 19, -1);
    let mut dst = [0u8; 512];
    // The arrays include a canary byte past every requested read.
    unsafe {
        for path in [c"io:/", c"io:/absent"] {
            assert_eq!((a.open)(&mut h, path.as_ptr(), READ), NOT_FOUND);
        }
        assert_eq!((a.read)(&mut got, 0, 0, dst.as_mut_ptr().cast(), 1), FAIL);
        assert_eq!(got, 0);
        assert_eq!((a.size)(&mut len, 0), FAIL);
        assert_eq!(len, -1);
        assert_eq!((a.resize)(0, 2), FAIL);
        assert_eq!((a.write)(0, 0, dst.as_ptr().cast(), 1, null()), FAIL);
        assert_eq!((a.mode)(0), 0);
        assert_eq!((a.flush)(0), 0);
        (a.close)(0);
        for i in 0..256usize {
            let mode = 2 + (i % 6) as i32;
            let src: [u8; 257] = std::array::from_fn(|j| (i * 43 + j * 151) as u8);
            let (n, at, keep) = (i * 41 % src.len(), i * 13 % 91, i * 19 % 383);
            let mut expect = [0; 512];
            expect[at..at + n].copy_from_slice(&src[..n]);
            let option = (i & 1) as u32;
            let opt = (&raw const option).cast();
            assert_eq!((a.open)(&mut h, name, mode), 0);
            assert!(h != 0 && h & 15 == 0);
            let trace =
                log.get_or_insert_with(|| BufReader::new(File::open("fs_io/reads.tsv").unwrap()));
            h |= i as u64 & 7;
            assert_eq!((a.mode)(h), mode);
            assert_eq!((a.resize)(h, 0), 0);
            assert_eq!((a.resize)(h, 64), 0);
            assert_eq!((a.write)(h, at as i64, src.as_ptr().cast(), n, opt), 0);
            assert_eq!((a.flush)(h), 0);
            assert_eq!((a.size)(&mut len, h), 0);
            assert_eq!(
                len,
                if n > 0 && at + n > 64 {
                    (at + n) as i64
                } else {
                    64
                }
            );
            assert_eq!((a.resize)(h, keep as i64), 0);
            (a.close)(h);
            assert_eq!((a.mode)(h), 0);
            assert_eq!((a.open)(&mut h, name, READ), 0);
            assert_eq!((a.size)(&mut len, h), 0);
            assert_eq!(len, keep as i64);
            let (off, want) = (i * 7 % 199, i * 101 % 401);
            let take = keep.saturating_sub(off).min(want);
            got = usize::MAX;
            dst.fill(0x5a);
            let r = if i & 1 != 0 {
                (a.read)(&mut got, h, off as i64, dst.as_mut_ptr().cast(), want)
            } else {
                (a.read_opt)(&mut got, h, off as i64, dst.as_mut_ptr().cast(), want, opt)
            };
            assert_eq!(r, 0);
            assert_eq!(got, take);
            assert_eq!(dst[..got], expect[off..off + got]);
            assert_eq!(dst[got], 0x5a);
            check_log(trace, &dst, &expect, off, take);
            dst.fill(0x6b);
            let r = if i & 2 != 0 {
                (a.read_exact)(h, off as i64, dst.as_mut_ptr().cast(), want)
            } else {
                (a.read_exact_opt)(h, off as i64, dst.as_mut_ptr().cast(), want, opt)
            };
            assert_eq!(r, if take == want { 0 } else { FAIL });
            assert_eq!(dst[..take], expect[off..off + take]);
            assert_eq!(dst[take], 0x6b);
            check_log(trace, &dst, &expect, off, take);
            assert_eq!((a.read_exact)(h, 0, dst.as_mut_ptr().cast(), keep), 0);
            assert_eq!(dst[..keep], expect[..keep]);
            check_log(trace, &dst, &expect, 0, keep);
            if i.is_multiple_of(32) {
                got = 7;
                assert_eq!((a.read)(&mut got, h, -1, dst.as_mut_ptr().cast(), 1), FAIL);
                assert_eq!(got, 7);
                assert_eq!((a.write)(h, 0, src.as_ptr().cast(), 1, null()), FAIL);
                assert_eq!((a.resize)(h, 1), FAIL);
            }
            (a.close)(h);
        }
    }
    let mut log = log.unwrap();
    assert!(log.fill_buf().unwrap().is_empty());
    drop(log);
    unset("DM_FSLOG");
    unset("DM_FSLOG_HASH");
    println!(
        "file I/O: 256 positional read/write, size, mode and EOF rounds, 768 verified trace rows"
    );
}

fn word(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn wide(data: &mut [u8], at: usize, value: u64) {
    data[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

// Plain synthetic ARH1 index with two leaves, a partial strings word,
// nonsequential IDs and a permuted table.
fn archive_index(i: usize) -> [u8; 176] {
    let mut data = [0; 176];
    data[..4].copy_from_slice(b"arh1");
    data[49] = b'b';
    data[64..128].fill(0xff);
    for (off, value) in [
        (8, 8),
        (12, 48),
        (16, 13),
        (20, 64),
        (24, 64),
        (28, 128),
        (32, 2),
        (36, 0xf3f35353),
        (51, 73 + i as u32),
        (56, 0),
        (64, u32::from(b'/') ^ 1),
        (72, 100),
        (76, 0),
        (104, u32::MAX),
        (108, 1),
        (112, u32::MAX - 6),
        (116, 1),
        (144, 2),
        (148, 0),
        (164, 9),
        (168, 3),
        (172, 73 + i as u32),
    ] {
        word(&mut data, off, value);
    }
    data
}

fn archive(a: &Api) {
    const N: usize = 40;
    for dir in ["archives", "archives/97", "archives/mod", "archives/other"] {
        mkdir(dir, 0o700);
    }
    set("DM_AOC_DIR", "archives");
    set("DM_AOC_OVERLAY_97", "archives/mod///::archives/mod");
    set("DM_ROMFS_OVERLAY", "archives/other");
    for i in 0..N {
        for dir in ["97", "mod", "other"] {
            mkdir(format!("archives/{dir}/{i}"), 0o700);
        }
        put(format!("archives/97/{i}/f.arh"), archive_index(i));
        put(format!("archives/97/{i}/f.ard"), vec![i as u8 + 1; i]);
        let path = format!("archives/mod/{i}/AB");
        let overlay = vec![i as u8 + 128; i + 1];
        if i == 7 {
            put("archives/mod/link-target", overlay);
            symlink("../link-target", path).unwrap();
        } else {
            put(path, overlay);
        }
        put(format!("archives/other/{i}/ab"), "ignored");
        put(format!("archives/other/{i}/b"), "second");
        if i.is_multiple_of(5) {
            put(format!("archives/97/{i}/b"), "loose");
        }
    }
    // Exercise more negative entries than the cache ring can hold.
    for i in 0..80 {
        let mut index = archive_index(i);
        word(&mut index, 12 + 4 * (i % 6), u32::MAX - i as u32);
        put(format!("archives/97/bad{i}.arh"), index);
        put(format!("archives/97/bad{i}.ard"), "base");
    }
    let mut handles = [0u64; N];
    let (mut h, mut got, mut size) = (0, 0, 0);
    let mut data = [0u8; 256];
    let arc = c"arc".as_ptr();
    unsafe {
        assert_eq!((a.mount_aoc)(arc, 97, null_mut(), 0), 0);
        for i in 0..80 {
            let path = text(format!("arc:/bad{i}.ard"));
            assert_eq!((a.open)(&mut h, path.as_ptr(), READ), 0);
            assert_eq!(
                (a.read)(&mut got, h, 0, data.as_mut_ptr().cast(), data.len()),
                0
            );
            assert_eq!(got, 4);
            assert_eq!(&data[..4], b"base");
            (a.close)(h);
        }
        assert_ne!((a.open)(&mut h, c"arc:/1/f.ard".as_ptr(), WRITE), 0);
        for (i, handle) in handles.iter_mut().enumerate() {
            let first = i.next_multiple_of(16);
            let second = (first + i + 1).next_multiple_of(16);
            let path = text(format!(r"arc:\{i}\f.arh"));
            assert_eq!((a.open)(&mut h, path.as_ptr(), READ), 0);
            assert_eq!(h >> 61, 1);
            assert_eq!(
                (a.read)(&mut got, h, 0, data.as_mut_ptr().cast(), data.len()),
                0
            );
            let mut index = archive_index(i);
            wide(&mut index, 152, first as u64);
            word(&mut index, 160, i as u32 + 1);
            word(&mut index, 164, 0);
            word(&mut index, 168, 1);
            if !i.is_multiple_of(5) {
                wide(&mut index, 128, second as u64);
                word(&mut index, 136, 6);
                word(&mut index, 144, 0);
            }
            assert_eq!(got, index.len());
            assert_eq!(data[..got], index);
            (a.close)(h);
            let path = text(format!("arc:/{i}/f.ard"));
            assert_eq!((a.open)(handle, path.as_ptr(), READ), 0);
            assert_eq!((a.mode)(*handle), READ);
            assert_eq!((a.mode)(h), 0);
            assert_ne!((a.size)(&mut size, h), 0);
            assert_ne!((a.read)(&mut got, h, 0, data.as_mut_ptr().cast(), 4), 0);
            assert_eq!(got, 0);
        }
        // Keep all handles live across unmount and both LRU evictions.
        for round in 0..320 {
            if round == 160 {
                (a.unmount)(arc);
            }
            let i = round * 17 % N;
            let first = i.next_multiple_of(16);
            let second = (first + i + 1).next_multiple_of(16);
            let len = if i.is_multiple_of(5) {
                first + i + 1
            } else {
                second + 6
            };
            let mut expect = [0u8; 256];
            expect[..i].fill(i as u8 + 1);
            expect[first..first + i + 1].fill(i as u8 + 128);
            expect[second..second + 6].copy_from_slice(b"second");
            let off = if round < N {
                0
            } else {
                (round * 13 % (len + 11)) as i64 - 2
            };
            let n = if round < N { 256 } else { round * 7 % 131 };
            let want = len.saturating_sub(off as usize).min(n);
            assert_eq!((a.size)(&mut size, handles[i]), 0);
            assert_eq!(size, len as i64);
            data.fill(0xcc);
            assert_eq!(
                (a.read)(&mut got, handles[i], off, data.as_mut_ptr().cast(), n),
                0
            );
            assert_eq!(got, want);
            if got != 0 {
                assert_eq!(data[..got], expect[off as usize..off as usize + got]);
            }
            assert_eq!(data[got], 0xcc);
            println!("arc {round} {i} {off} {n} {got} {:02x}", data[0]);
        }
        for handle in handles {
            (a.close)(handle);
        }
        unset("DM_AOC_OVERLAY_97");
        assert_eq!((a.mount_aoc)(arc, 97, null_mut(), 0), 0);
        assert_eq!((a.open)(&mut h, c"arc:/1/f.ard".as_ptr(), READ), 0);
        assert_eq!((a.read)(&mut got, h, 16, data.as_mut_ptr().cast(), 7), 0);
        assert_eq!(got, 7);
        assert_eq!(&data[..7], b"ignored");
        (a.close)(h);
        (a.unmount)(arc);
    }
    unset("DM_ROMFS_OVERLAY");
    archive_image(a);
}

fn archive_image(a: &Api) {
    // Nonzero payload offsets and numeric overlay order (11 before 103).
    let mut image = image_header(256, 82, 3);
    image.resize(256, 0);
    image[41..46].copy_from_slice(b"first");
    image[79..255].copy_from_slice(&archive_index(2));
    entry(&mut image, 1, 2, 0, 0, false);
    entry(&mut image, 41, 5, 0, 5, true);
    entry(&mut image, 79, 176, 5, 5, true);
    image.extend(b"f.ardf.arh");
    assert_eq!(image.len(), 338);
    put("archives/98.img", image);
    mkdir("archives/image", 0o700);
    mkdir("archives/later", 0o700);
    put("archives/image/ab", "selected");
    put("archives/later/ab", "wrong");
    put("archives/later/b", []);
    symlink(".", "archives/image/loop").unwrap();
    set("DM_AOC_OVERLAY_103", "archives/later");
    set("DM_AOC_OVERLAY_11", "archives/image");
    let label = c"imgvf".as_ptr();
    let path = c"imgvf:/f.ard".as_ptr();
    let (mut h, mut got, mut size) = (0, 0, 0);
    let mut data = [0u8; 256];
    unsafe {
        assert_eq!((a.mount_aoc)(label, 98, null_mut(), 0), 0);
        assert_eq!((a.open)(&mut h, path, READ), 0);
        assert_eq!(h >> 61, 1);
        assert_eq!((a.size)(&mut size, h), 0);
        assert_eq!(size, 24);
        (a.unmount)(label);
        assert_eq!(
            (a.read)(&mut got, h, 0, data.as_mut_ptr().cast(), data.len()),
            0
        );
        assert_eq!(got, 24);
        assert_eq!(&data[..5], b"first");
        assert_eq!(&data[16..24], b"selected");
        File::options()
            .write(true)
            .open("archives/image/ab")
            .unwrap()
            .set_len(3)
            .unwrap();
        assert_eq!((a.read)(&mut got, h, 14, data.as_mut_ptr().cast(), 10), 0);
        assert_eq!(got, 5);
        assert_eq!(&data[..5], b"\0\0sel");
        (a.close)(h);
        // Replacing the complete index suppresses individual member edits.
        mkdir("archives/full", 0o700);
        put("archives/full/f.arh", "index");
        set("DM_AOC_OVERLAY_98", "archives/full");
        assert_eq!((a.mount_aoc)(label, 98, null_mut(), 0), 0);
        assert_eq!((a.open)(&mut h, path, READ), 0);
        assert_eq!(
            (a.read)(&mut got, h, 0, data.as_mut_ptr().cast(), data.len()),
            0
        );
        assert_eq!(got, 5);
        assert_eq!(&data[..5], b"first");
        (a.close)(h);
        (a.unmount)(label);
    }
    for name in [
        "DM_AOC_OVERLAY_98",
        "DM_AOC_OVERLAY_11",
        "DM_AOC_OVERLAY_103",
        "DM_AOC_DIR",
    ] {
        unset(name);
    }
}

const MIB: i64 = 1 << 20;
const RECORDS: [&str; 3] = [
    "storage/save.size",
    "storage/save_user2.size",
    "storage/save_device.size",
];

fn cache_page(a: &Api, id: i32, first: usize) {
    // The list predates deletion. Both reads start one byte off alignment.
    #[repr(align(8))]
    struct Page([u8; 98]);
    let mut page = Page([0xa5; 98]);
    let rows = &mut page.0;
    let mut expected = [0xa5; 98];
    expected[1..97].fill(0);
    for (k, value) in [1, id, 65535].into_iter().enumerate() {
        expected[1 + 32 * k..5 + 32 * k].copy_from_slice(&value.to_le_bytes());
    }
    unsafe {
        let mut h = 0;
        assert_eq!((a.open_cache_list)(&mut h), 0);
        assert_ne!(h, 0);
        assert_eq!((a.delete_cache)(id), 0);
        assert_eq!((a.cache_size)(null_mut(), null_mut(), id), NO_TARGET);
        let mut count = 1;
        assert_eq!((a.read_cache_list)(&mut count, null_mut(), h, -1), 0);
        assert_eq!(count, 0);
        assert_eq!(
            (a.read_cache_list)(&mut count, rows[1..].as_mut_ptr().cast(), h, first as i32),
            0
        );
        assert_eq!(count, first as i32);
        let at = 1 + 32 * first;
        assert_eq!(rows[at], 0xa5);
        assert_eq!(
            (a.read_cache_list)(&mut count, rows[at..].as_mut_ptr().cast(), h, 3),
            0
        );
        assert_eq!(count, 3 - first as i32);
        assert_eq!(*rows, expected);
        (a.close_cache_list)(h);
        (a.close_cache_list)(h);
        assert_eq!(
            (a.read_cache_list)(&mut count, rows.as_mut_ptr().cast(), h, 1),
            FAIL
        );
        assert_eq!(count, 0);
    }
}

fn capacities(a: &Api, users: [Input; 3]) {
    let seeds = [
        None,
        Some("1 0"),
        Some("-3 5"),
        Some("0 10"),
        Some("92000000 0\n"),
        Some("3 99000000 "),
        Some("1024000000 100 tail"),
        Some("40000000+50000000"),
        Some("?"),
        Some("1024000000 99999999\n"),
        Some("3"),
    ];
    for i in 0..256usize {
        // Independently vary the account, device and cache fields, then
        // truncate the final field for selected trials.
        let base = (8 + i as i64 % 29) * MIB;
        let j = (1 + i as i64 % 5) * MIB;
        let mut info = [0u8; 0x3190];
        for (at, value) in [
            (0x3080, if i.is_multiple_of(13) { 0 } else { base }),
            (0x3088, if i.is_multiple_of(23) { -1 } else { j }),
            (0x3090, base + MIB),
            (0x3098, 2 * j),
            (
                0x3148,
                if i.is_multiple_of(19) {
                    0
                } else {
                    base + 6 * MIB
                },
            ),
            (0x3150, if i.is_multiple_of(17) { 0 } else { j * 4 }),
            (0x3158, base + 7 * MIB),
            (0x3160, 4 * j),
            (
                0x3170,
                if i.is_multiple_of(7) {
                    0
                } else {
                    base + i as i64
                },
            ),
            (0x3178, if i.is_multiple_of(7) { 0 } else { j - i as i64 }),
            (0x3180, (base + j) * i as i64),
            (0x3188, 65535 - i as i64 * 239),
        ] {
            info[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        let lengths = [0x3081, 0x3150, 0x3177, 0x3189, 0x318a];
        let length = lengths.get(i % 16).copied().unwrap_or(info.len());
        put("storage/control.nacp", &info[..length]);
        let slot = i % 3;
        let record = RECORDS[slot];
        if Path::new(record).exists() {
            fs::remove_file(record).unwrap();
        }
        let seed = seeds[i % seeds.len()];
        if let Some(value) = seed {
            put(record, value);
        }
        let s = [
            base,
            -1,
            base + 1,
            base + 3 * MIB,
            0,
            base + 7 * MIB,
            base + 9 * MIB,
            1,
        ][i % 8];
        let t = [j, 4 * j, 3 * j + 1, -2, 0, 3 * j, 5 * j][(i / 8 + i) % 7];
        let (mut data, mut journal, mut max_data, mut max_journal) = (-1, -1, -1, -1);
        let id = 3 + (i * 3193 % 64000) as i32;
        unsafe {
            let result = if slot == 2 {
                let r = (a.extend_device)(s, t);
                assert_eq!((a.device_size)(&mut data, &mut journal), 0);
                r
            } else {
                let r = (a.extend_save)(users[slot], s, t);
                assert_eq!((a.save_size)(&mut data, &mut journal, users[slot]), 0);
                r
            };
            assert_eq!((a.save_max)(&mut max_data, &mut max_journal), 0);
            println!("save {i} {result:x} {data} {journal} {max_data} {max_journal}");
            if i.is_multiple_of(13) {
                assert_eq!((a.save_size)(null_mut(), null_mut(), users[0]), 0);
                assert_eq!((a.device_size)(null_mut(), null_mut()), 0);
                assert_eq!((a.save_max)(null_mut(), null_mut()), 0);
            }
            let mut index = -1;
            data = -1;
            let result = (a.cache_max)(&mut index, &mut data);
            println!("max {i} {result:x} {index} {data}");
            assert_eq!((a.create_cache)(id, s, t), 0);
            assert_eq!((a.create_cache)(id, 999, 999), 0);
            assert_eq!((a.cache_size)(&mut data, &mut journal, id), 0);
            assert_eq!((data, journal), (s, t));
            let record = format!("storage/tmp_cache{id}.size");
            if let Some(value) = seed {
                put(record, value);
            } else {
                fs::remove_file(record).unwrap();
            }
            assert_eq!((a.cache_size)(&mut data, &mut journal, id), 0);
            println!("cache {i} {data} {journal}");
        }
        cache_page(a, id, i % 4);
    }
}

fn storage(a: &Api) {
    let ids = [[UID0, UID1], [UID0 + 1, UID1], [0, 0]];
    let users = ids.each_ref().map(|user| user.as_ptr().cast());
    mkdir("storage", 0o755);
    set("DM_TEMP", "storage/tmp");
    set("DM_CONTROL_NACP", "storage/control.nacp");
    set("DM_SAVE", "storage/save///");
    put("storage/save.users", "nxnative-users-1 03\n");
    for name in ["01", "65536", "0x7", "65535"] {
        mkdir(format!("storage/tmp_cache{name}"), 0o755);
    }
    symlink("tmp_cache65535", "storage/tmp_cache1").unwrap();
    put("storage/tmp_cache2", "file");
    unsafe {
        let mut handles = [0; 17];
        for (i, h) in handles.iter_mut().enumerate() {
            assert_eq!((a.open_cache_list)(h), if i < 16 { 0 } else { FAIL });
        }
        for &h in &handles[..16] {
            (a.close_cache_list)(h);
        }
        let mut count = 1;
        assert_eq!((a.read_cache_list)(&mut count, null_mut(), 0, 0), FAIL);
        assert_eq!(count, 0);
        let (mut data, mut journal, mut index) = (-1, -1, -1);
        assert_eq!((a.cache_max)(&mut index, &mut data), NO_TARGET);
        assert_eq!((index, data), (-1, -1));
        assert_eq!((a.save_size)(&mut data, &mut journal, users[2]), NO_TARGET);
        assert_eq!((data, journal), (-1, -1));
        assert_eq!((a.save_size)(null_mut(), null_mut(), null()), NO_TARGET);
        assert_eq!((a.extend_save)(null(), 0, 0), NO_TARGET);
        assert_eq!((a.save_existing)(u64::MAX, users[0]), 0);
        assert_eq!((a.save_exists)(users[2]), 0);
        assert_eq!((a.save_existing)(0, users[0]), 1);
        assert_eq!((a.save_exists)(users[0]), 1);
        assert_eq!(
            (a.save_ro)(c"foreign".as_ptr(), u64::MAX, users[0]),
            NO_TARGET
        );
        assert_eq!((a.mount_save)(c"baduid".as_ptr(), users[2]), NO_TARGET);
        let mut flag = 1;
        assert_eq!((a.restore_flag)(&mut flag, c"unused".as_ptr()), 0);
        assert_eq!(flag, 0);
        assert_eq!((a.ensure_save)(users[0]), 0);
        assert_eq!((a.free_space)(&mut data, c"unused".as_ptr()), 0);
        assert_eq!(data, 256 * MIB);
        assert_eq!((a.save_max)(&mut data, &mut journal), 0);
        assert_eq!((data, journal), (512 * MIB, 256 * MIB));
        capacities(a, users);
        // Cache mounts create the directory without a size record.
        let cache = c"cachecheck".as_ptr();
        assert_eq!((a.mount_cache0)(cache), 0);
        assert_eq!((a.mounted)(cache), 1);
        assert!(Path::new("storage/tmp_cache0").is_dir());
        assert!(!Path::new("storage/tmp_cache0.size").exists());
        (a.unmount)(cache);
        assert_eq!((a.mounted)(cache), 0);
        assert_eq!((a.mount_cache)(cache, 42), 0);
        assert!(Path::new("storage/tmp_cache42").is_dir());
        (a.unmount)(cache);
        // Read-only saves open the committed directory on first use.
        let read = c"readcheck".as_ptr();
        put("storage/save", "x");
        assert_eq!((a.save_ro)(read, 0, users[0]), NO_TARGET);
        fs::remove_file("storage/save").unwrap();
        assert_eq!((a.save_ro)(read, 0, users[0]), 0);
        assert_eq!((a.mounted)(read), 1);
        assert!(Path::new("storage/save").is_dir());
        assert!(!Path::new("storage/save.work").exists());
        (a.unmount)(read);
        assert_eq!((a.mounted)(read), 0);
        assert_eq!((a.save_ro)(read, 0, users[1]), 0);
        assert!(Path::new("storage/save_user2").is_dir());
        (a.unmount)(read);
        // Failed publication preserves the previous directory and discards
        // the temporary file.
        if Path::new(RECORDS[0]).exists() {
            fs::remove_file(RECORDS[0]).unwrap();
        }
        mkdir(RECORDS[0], 0o755);
        assert_eq!((a.extend_save)(users[0], 36 * MIB, 0), FAIL);
        assert!(!Path::new("storage/save.size.tmp").exists());
        fs::remove_dir(RECORDS[0]).unwrap();
        unset("DM_SAVE");
        assert_eq!((a.extend_device)(1, 2), FAIL);
        assert_eq!((a.save_ro)(c"missing".as_ptr(), 0, users[0]), NO_TARGET);
        unset("DM_TEMP");
        unset("DM_CONTROL_NACP");
        set("DM_SAVE", "storage/device");
        let device = c"device".as_ptr();
        assert_eq!((a.mount_device)(device), 0);
        assert_eq!((a.mounted)(device), 1);
        (a.unmount)(device);
        unset("DM_SAVE");
    }
}

fn paths(a: &Api) {
    set("DM_TEMP", "work");
    set("DM_ROMFS", "readonly");
    mkdir("readonly", 0o755);
    unsafe {
        assert_eq!((a.mount_rom1)(c"rom".as_ptr()), 0);
        assert_eq!((a.mount_temp)(c"data".as_ptr()), 0);
        assert_eq!((a.mkdir)(c"rom:/".as_ptr()), EXISTS);
        assert_eq!((a.create)(c"rom:/f".as_ptr(), 1), FAIL);
        assert_eq!(
            (a.rename)(c"data:/f".as_ptr(), c"rom:/f".as_ptr()),
            0x2f2402
        );
        assert_eq!((a.create)(c"data:/bad-size".as_ptr(), -1), FAIL);
        for name in [
            c"data:/bad-size",
            c"data:/../work",
            c"data:/sub/../../missing",
            c"data",
            c"other:/",
        ] {
            absent(a, name);
        }
        let long = text(format!("data:/{}", "x".repeat(1145)));
        assert_eq!((a.mkdir)(long.as_ptr()), FAIL);
        let sand = c"data:/sand".as_ptr();
        assert_eq!((a.mkdir)(sand), 0);
        mkdir("outside", 0o700);
        symlink("../../outside", "work/sand/link").unwrap();
        assert_eq!((a.delete_tree)(c"data:/sand/link".as_ptr()), NOT_FOUND);
        assert_eq!((a.clean)(sand), 0);
        assert!(Path::new("outside").is_dir());
        assert!(!Path::new("work/sand/link").exists());
        assert!(!Path::new("work/sand/link").is_symlink());
        assert_eq!((a.rmdir)(sand), 0);
        assert_eq!((a.enable_file_cache)(c"data:/".as_ptr(), null_mut(), 0), 0);
        (a.disable_file_cache)(c"data:/".as_ptr());
        (a.enable_cache)(null_mut(), 0);
        (a.disable_cache)();
        (a.priority)(1);
        assert_eq!((a.log)(), 0);
        assert_eq!((a.log_mask)(u32::MAX), 0);
        // Exercise case collisions and both slash styles on APFS.
        let separators = [
            "/",
            "\\",
            "///",
            "/./",
            "/abc/../",
            "\\a/b/../..\\",
            "/././../x/../",
        ];
        for i in 0..256usize {
            let dir = text(format!("data:/p{i}"));
            let name = text(format!("data:/p{i}/Item{i}"));
            let alias = text(format!("data:/p{i}/item{i}"));
            let renamed = text(format!("data:/p{i}/renamed"));
            assert_eq!((a.mkdir)(dir.as_ptr()), 0);
            assert_eq!((a.mkdir)(dir.as_ptr()), EXISTS);
            assert_eq!((a.delete)(dir.as_ptr()), NOT_FOUND);
            let index = i % separators.len();
            let file = text(format!("data:/p{i}{}Item{i}", separators[index]));
            assert_eq!((a.create)(file.as_ptr(), i as i64), 0);
            is_file(a, &file);
            if index == 6 {
                absent(a, &name);
                assert_eq!((a.rename)(file.as_ptr(), name.as_ptr()), 0);
            }
            is_file(a, &name);
            absent(a, &alias);
            let length = 2 * i as i64 + 17;
            assert_eq!((a.create)(alias.as_ptr(), length), 0);
            is_file(a, &alias);
            assert_eq!((a.create)(alias.as_ptr(), 0), EXISTS);
            assert_eq!((a.rename)(alias.as_ptr(), name.as_ptr()), EXISTS);
            assert_eq!((a.rename)(alias.as_ptr(), renamed.as_ptr()), 0);
            absent(a, &alias);
            is_file(a, &renamed);
            let (mut h, mut size) = (0, -1);
            assert_eq!((a.open)(&mut h, renamed.as_ptr(), READ), 0);
            assert_eq!((a.size)(&mut size, h), 0);
            (a.close)(h);
            assert_eq!(size, length);
            assert_eq!((a.rmdir)(dir.as_ptr()), FAIL);
            assert_eq!((a.delete)(renamed.as_ptr()), 0);
            let dst = c"data:/dst".as_ptr();
            assert_eq!((a.rename_dir)(dir.as_ptr(), dst), 0);
            assert_eq!((a.clean)(dst), 0);
            let delete = if i & 1 == 1 { a.delete_tree } else { a.rmdir };
            assert_eq!(delete(dst), 0);
            println!("path {i} {size}");
        }
        // The lowest available descriptor is zero. The corresponding
        // handle is distinct from null and must be closed by teardown.
        let leaked = c"data:/leaked";
        assert_eq!((a.create)(leaked.as_ptr(), 0), 0);
        close(0);
        let mut h = 0;
        assert_eq!((a.open)(&mut h, leaked.as_ptr(), READ | WRITE), 0);
        assert_eq!(h, 0x10);
        let fd = ((h >> 4) - 1) as i32;
        assert_eq!(fd, 0);
        (a.close)(0);
        assert!(fcntl(fd, 1) >= 0);
        assert_eq!((a.write)(h | 7, 0, b"z".as_ptr().cast(), 1, null()), 0);
        let mut byte = 0u8;
        assert_eq!((a.read_exact)(h, 0, (&raw mut byte).cast(), 1), 0);
        assert_eq!(byte, b'z');
        (a.teardown)();
        assert!(fcntl(fd, 1) < 0);
        assert_eq!(*__error(), 9);
        assert_eq!((a.mounted)(c"data".as_ptr()), 0);
        assert_eq!((a.mounted)(c"rom".as_ptr()), 0);
        assert_eq!((a.mount_temp)(c"data".as_ptr()), 0);
        is_file(a, leaked);
    }
}

fn load_one(file: &str) -> u8 {
    fs::read(file).unwrap()[0]
}

fn commit(a: &Api) {
    let uid = [UID0 + 1, UID1];
    set("DM_SAVE", "primary");
    set("DM_TEMP", "temp");
    set("DM_TEST_FS_FAIL", "write:2:28");
    mkdir("primary", 0o755);
    put(r"primary/\sub\old", b"x");
    put(r"primary/\..\bad", b"x");
    put("primary/file", b"0");
    let p = c"p".as_ptr();
    let alias = c"alias".as_ptr();
    let second = c"second".as_ptr();
    let tmp = c"tmp".as_ptr();
    let path = c"p:/file".as_ptr();
    let other = c"alias:/file".as_ptr();
    unsafe {
        assert_eq!((a.mount_save)(p, null()), 0);
        assert_eq!((a.mount_save)(alias, null()), 0);
        assert_eq!((a.mount_save)(second, uid.as_ptr().cast()), 0);
        assert_eq!((a.mount_temp)(tmp), 0);
        assert_eq!((a.mount_save)(p, null()), MOUNT_EXISTS);
        is_file(a, c"p:/sub/old");
        assert!(!Path::new("bad").exists());
        let batch = [tmp, p, alias];
        let mixed = [p, second];
        let bad = [p, null()];
        let large = [c"01234567890123456789012345678901".as_ptr()];
        assert_eq!((a.commit_list)(null(), 0), 0);
        assert_eq!((a.commit)(c"missing".as_ptr()), 0);
        assert_eq!((a.commit_list)(null(), 1), FAIL);
        assert_eq!((a.commit_list)(batch.as_ptr(), -1), FAIL);
        assert_eq!((a.commit_list)(batch.as_ptr(), 513), FAIL);
        assert_eq!((a.commit_list)(bad.as_ptr(), 2), FAIL);
        assert_eq!((a.commit_list)(large.as_ptr(), 1), FAIL);
        assert_eq!((a.commit_list)(mixed.as_ptr(), 2), FAIL);
        assert_eq!((a.count)(), 0);
        let mut h = 0;
        assert_eq!((a.open)(&mut h, other, WRITE), 0);
        assert_eq!((a.write)(h, 0, b"1".as_ptr().cast(), 1, null()), 0);
        assert_eq!((a.write)(h, 0, b"2".as_ptr().cast(), 1, null()), FAIL);
        assert_eq!((a.create)(c"second:/f".as_ptr(), 4), 0);
        assert_eq!((a.commit)(second), 0);
        assert_eq!(SYNCS[1].load(Relaxed), 1);
        assert_eq!(SYNCS[0].load(Relaxed), 0);
        assert_eq!(load_one("primary/file"), b'0');
        set("DM_TEST_FS_FAILAT", "reclone");
        assert_eq!((a.commit_list)(batch.as_ptr(), 3), FAIL);
        assert_eq!(load_one("primary.work/file"), b'1');
        assert_eq!((a.commit)(p), FAIL);
        assert_eq!(load_one("primary.work/file"), b'0');
        assert_eq!((g_nfail, g_lasterr), (2, ENOSPC));
        assert_eq!((a.write)(h, 0, b"3".as_ptr().cast(), 1, null()), FAIL);
        assert_eq!((a.resize)(h, 9), FAIL);
        (a.close)(h);
        set("DM_TEST_FS_FAILAT", "guestname,renameback");
        assert_eq!((a.rename)(other, c"alias:/wrong".as_ptr()), FAIL);
        is_file(a, c"p:/wrong");
        assert_eq!((a.commit)(alias), FAIL);
        absent(a, c"p:/wrong");
        is_file(a, c"p:/file");
        assert_eq!((g_nfail, g_lasterr), (3, ENOSPC));
        unset("DM_TEST_FS_FAILAT");
        let mut prev = b'0';
        for i in 0..208u64 {
            let value = (i * 71 + 7) as u8;
            assert_eq!(
                (a.open)(&mut h, if i % 2 != 0 { path } else { other }, WRITE),
                0
            );
            assert_eq!((a.write)(h, 0, (&raw const value).cast(), 1, null()), 0);
            assert_eq!(load_one("primary/file"), prev);
            (a.close)(h);
            assert_eq!((a.delete)(c"p:/missing".as_ptr()), NOT_FOUND);
            assert_eq!((a.create)(path, 0), EXISTS);
            assert_eq!((a.delete)(c"alias:/sub".as_ptr()), NOT_FOUND);
            let result = match i % 4 {
                0 => (a.commit_list)(batch.as_ptr(), 3),
                1 => (a.commit_opt)(alias, null()),
                2 => (a.commit_save)(p),
                _ => (a.commit)(alias),
            };
            assert_eq!(result, 0);
            assert_eq!(load_one("primary/file"), value);
            assert_eq!((a.count)(), i + 2);
            assert_eq!(SYNCS[0].load(Relaxed), i as usize + 1);
            println!("commit {i} {value} {}", (a.count)());
            prev = value;
        }
        let primary = c"primary".as_ptr();
        assert_eq!((a.snapshot)(primary, c"snapshot".as_ptr()), 0);
        assert_eq!(load_one("snapshot/file"), prev);
        assert_eq!((a.snapshot)(primary, c"fail".as_ptr()), -1);
        assert_eq!(*__error(), ENOSPC);
        assert_eq!(DISCARDED.load(Relaxed), 1);
        assert_eq!((a.open)(&mut h, other, WRITE), 0);
        (a.unmount)(p);
        assert_eq!((a.write)(h, 0, b"!".as_ptr().cast(), 1, null()), 0);
        (a.unmount)(alias);
        assert_eq!((a.write)(h, 0, b"?".as_ptr().cast(), 1, null()), FAIL);
        assert_eq!((a.mount_save)(p, null()), 0);
        assert_eq!((a.write)(h, 0, b"?".as_ptr().cast(), 1, null()), FAIL);
        (a.close)(h);
        assert_eq!(load_one("primary.work/file"), prev);
        (a.unmount)(p);
        set("DM_TEST_FS_FAILAT", "mountclone");
        let ro = c"ro".as_ptr();
        assert_eq!((a.mount_save)(ro, null()), 0);
        assert_eq!((g_nfail, g_lasterr), (4, ENOSPC));
        assert_eq!((a.create)(c"ro:/file".as_ptr(), 0), EXISTS);
        assert_eq!((a.create)(c"ro:/new".as_ptr(), 0), FAIL);
        assert_eq!((a.open)(&mut h, c"ro:/file".as_ptr(), WRITE), FAIL);
        assert_eq!((a.commit)(ro), 0);
        assert_eq!(load_one("primary/file"), prev);
    }
}

// Closed IDs deliberately diverge from the C reference. Never exercise
// these IDs there: they could close another owner's file.
fn stale_file(a: &Api, h: u64) {
    let mut len = -1;
    let mut got = 7;
    let mut byte = b'x';
    unsafe {
        assert_eq!((a.mode)(h), 0);
        assert_eq!((a.size)(&mut len, h), FAIL);
        assert_eq!(len, -1);
        assert_eq!((a.read)(&mut got, h, 0, (&raw mut byte).cast(), 1), FAIL);
        assert_eq!((got, byte), (0, b'x'));
        assert_eq!((a.write)(h, 0, b"!".as_ptr().cast(), 1, null()), FAIL);
        assert_eq!((a.resize)(h, 0), FAIL);
        (a.close)(h);
        (a.close)(h | 7);
    }
}

static READING: AtomicU64 = AtomicU64::new(0);
static REPLACEMENT: AtomicU64 = AtomicU64::new(0);

// Replace the guest handle once, while a read still holds its file.
#[unsafe(no_mangle)]
extern "C" fn dm_guest_write_prepare(_: Buf, _: usize) {
    let h = READING.swap(0, Relaxed);
    if h != 0 {
        let a = API.get().unwrap();
        let mut replacement = 0;
        unsafe {
            (a.close)(h);
            assert_eq!((a.open)(&mut replacement, c"safe:/other".as_ptr(), READ), 0);
        }
        REPLACEMENT.store(replacement, Relaxed);
    }
}

fn ownership(a: &Api, arm32: bool) {
    use std::os::fd::IntoRawFd;
    const LOCK_EX_NB: i32 = 2 | 4;
    const EWOULDBLOCK: i32 = 35;
    mkdir("owned", 0o755);
    put("owned/first", b"A");
    put("owned/other", b"B");
    set("DM_TEMP", "owned");
    let safe = c"safe".as_ptr();
    let first = c"safe:/first".as_ptr();
    let mode = READ | WRITE;
    unsafe {
        assert_eq!((a.mount_temp)(safe), 0);
        close(0);
        let mut old = 0;
        assert_eq!((a.open)(&mut old, first, mode), 0);
        assert_eq!(old, 0x10);
        (a.close)(old);
        for i in 0..256u64 {
            // Reuse the lowest free descriptor for an unrelated host file,
            // another guest file and then across teardown.
            let locked = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open("store.lock")
                .unwrap();
            let fd = locked.as_raw_fd();
            assert_eq!(fd, 0);
            assert_eq!(flock(fd, LOCK_EX_NB), 0);
            assert_eq!(locked.write_at(b"k", 0).unwrap(), 1);
            stale_file(a, old | (i & 15));
            stale_file(a, (fd as u64 + 1) << 4);
            let mut byte = 0u8;
            assert_eq!(
                locked.read_at(std::slice::from_mut(&mut byte), 0).unwrap(),
                1
            );
            assert_eq!(byte, b'k');
            let contender = File::options()
                .read(true)
                .write(true)
                .open("store.lock")
                .unwrap();
            assert!(flock(contender.as_raw_fd(), LOCK_EX_NB) < 0);
            assert_eq!(*__error(), EWOULDBLOCK);
            assert_eq!(close(contender.into_raw_fd()), 0);
            assert_eq!(close(locked.into_raw_fd()), 0);
            let mut live = 0;
            assert_eq!((a.open)(&mut live, first, mode), 0);
            assert_ne!(live, old);
            assert_eq!(live & 15, 0);
            if arm32 {
                assert_eq!(live, live as u32 as u64);
                assert_ne!(live & 0xf0000000, 0x40000000);
            } else {
                assert!(live > u32::MAX as u64);
                assert_eq!((live >> 4) & 0x1ffff, 1);
                stale_file(a, live as u32 as u64);
            }
            stale_file(a, old);
            let expected = (i * 137 + 13) as u8;
            assert_eq!((a.mode)(live), mode);
            assert_eq!(
                (a.write)(live | (i & 15), 0, (&raw const expected).cast(), 1, null()),
                0
            );
            READING.store(live, Relaxed);
            assert_eq!((a.read_exact)(live, 0, (&raw mut byte).cast(), 1), 0);
            assert_eq!(byte, expected);
            assert_eq!(READING.load(Relaxed), 0);
            let replacement = REPLACEMENT.load(Relaxed);
            assert_ne!(live, replacement);
            stale_file(a, live);
            assert_eq!((a.read_exact)(replacement, 0, (&raw mut byte).cast(), 1), 0);
            assert_eq!(byte, b'B');
            if i % 8 == 0 {
                (a.teardown)();
                assert_eq!((a.mount_temp)(safe), 0);
            } else {
                (a.close)(replacement);
            }
            stale_file(a, replacement);
            old = live;
        }
    }
}
