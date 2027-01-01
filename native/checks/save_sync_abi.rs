// SPDX-License-Identifier: MIT
//! Client side of the pinned save_sync.h ABI. Both binaries call these same
//! exported symbols, even when the implementation is in the same crate.

use std::ffi::{CStr, c_char};
use std::mem::offset_of;
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::thread;
use std::time::Duration;

pub(super) type Text = *const c_char;
pub(super) const SAVE: Text = c"save".as_ptr();
pub(super) const TITLE: Text = c"a1b2".as_ptr();
pub(super) const LOCK_BUSY: i32 = 1;
pub(super) const LOCK_ERR: i32 = -1;
pub(super) const READ_UNAVAILABLE: i32 = -1;
pub(super) const READ_MALFORMED: i32 = 1;
pub(super) const STORE_STALE: i32 = 0;

// Darwin errno values. EWOULDBLOCK is the same as EAGAIN.
pub(super) const EAGAIN: i32 = 35;
pub(super) const ERANGE: i32 = 34;
pub(super) const ENOENT: i32 = 2;
const EIO: i32 = 5;

#[repr(C)]
#[derive(Default)]
pub struct CloudId {
    pub present: i32,
    reserved: i32,
    pub dev: u64,
    pub ino: u64,
    pub size: i64,
    pub mtime_sec: i64,
    pub mtime_nsec: i64,
}

#[repr(C)]
pub(super) struct Meta {
    pub hash: [u8; 33],
    pub saved: i64,
    pub title: [u8; 24],
    device: [u8; 64],
    pub files: i32,
    pub bytes: i64,
}

// Validate the C header before either implementation writes into the Rust
// records. Clang emits one offset, a vertical bar and the declaration per row.
pub(super) fn check_layouts(layouts: &str) {
    fn check<T>(layouts: &str, fields: &[(&str, usize)]) {
        let record = layouts
            .split("*** Dumping AST Record Layout")
            .find(|record| {
                record.contains("save_sync.h:")
                    && record
                        .lines()
                        .any(|line| line.split_whitespace().last() == Some(fields[0].0))
            })
            .expect("missing save_sync.h record");
        assert!(record.contains(&format!(
            "[sizeof={}, align={}]",
            size_of::<T>(),
            align_of::<T>()
        )));
        for &(name, offset) in fields {
            let found = record.lines().find_map(|line| {
                let (at, field) = line.split_once('|')?;
                (field.split_whitespace().last()? == name)
                    .then(|| at.trim().parse::<usize>().unwrap())
            });
            assert_eq!(found, Some(offset), "{name}");
        }
    }
    check::<Meta>(
        layouts,
        &[
            ("hash", offset_of!(Meta, hash)),
            ("saved", offset_of!(Meta, saved)),
            ("title", offset_of!(Meta, title)),
            ("device", offset_of!(Meta, device)),
            ("files", offset_of!(Meta, files)),
            ("bytes", offset_of!(Meta, bytes)),
        ],
    );
    check::<CloudId>(
        layouts,
        &[
            ("present", offset_of!(CloudId, present)),
            ("dev", offset_of!(CloudId, dev)),
            ("ino", offset_of!(CloudId, ino)),
            ("size", offset_of!(CloudId, size)),
            ("mtime_sec", offset_of!(CloudId, mtime_sec)),
            ("mtime_nsec", offset_of!(CloudId, mtime_nsec)),
        ],
    );
}

pub(super) fn text(buf: &[u8]) -> &str {
    CStr::from_bytes_until_nul(buf).unwrap().to_str().unwrap()
}

impl Meta {
    pub fn new() -> Self {
        // The ABI record contains only bytes and integers.
        unsafe { std::mem::zeroed() }
    }

    pub fn hash(&self) -> &str {
        text(&self.hash)
    }
}

unsafe extern "C" {
    pub(super) fn ss_scan(save: Text, meta: *mut Meta) -> i32;
    pub(super) fn ss_pack(save: Text, title: Text, out: Text, meta: *mut Meta) -> i32;
    pub(super) fn ss_read(bundle: Text, into: Text, meta: *mut Meta) -> i32;
    pub(super) fn ss_decide(
        local: Text,
        base: Text,
        remote: Text,
        local_saved: i64,
        remote_saved: i64,
        ask: i32,
        both: *mut i32,
    ) -> i32;
    pub(super) fn ss_snapshot_committed_unlocked(save: Text, snap: Text) -> i32;
    pub(super) fn ss_discard_snapshot(snap: Text);
    pub(super) fn ss_fetch_copy(src: Text, dst: Text, id: *mut CloudId) -> i32;
    pub(super) fn ss_store_conditional(src: Text, dst: Text, id: *const CloudId) -> i32;

    pub(super) fn save_sync_report(
        save: Text,
        title: Text,
        folder: Text,
        wait: i32,
        out: *mut c_char,
        n: usize,
    ) -> i32;
    pub(super) fn save_sync_report_user(
        save: Text,
        title: Text,
        folder: Text,
        user: i32,
        wait: i32,
        out: *mut c_char,
        n: usize,
    ) -> i32;
    pub(super) fn save_store_acquire(base: Text) -> i32;
    pub(super) fn save_store_acquire_temp(base: Text, token: *mut u64) -> i32;
    pub(super) safe fn save_store_release(token: u64);
    pub(super) safe fn save_store_release_all();
    pub(super) safe fn save_sync_choice_used() -> i32;
    pub(super) fn save_sync_mount(save: Text, title: Text) -> i32;
    pub(super) fn save_sync_mount_user(
        save: Text,
        title: Text,
        user: i32,
        allow_choice: i32,
    ) -> i32;
    pub(super) safe fn save_sync_committed();
    pub(super) safe fn save_sync_committed_user(user: i32);
    pub(super) safe fn save_sync_flush(timeout: i32) -> i32;
    pub(super) fn save_sync_after_exit(save: Text, title: Text) -> i32;
    pub(super) fn save_sync_after_exit_user(save: Text, title: Text, user: i32) -> i32;
    pub(super) safe fn dm_save_sync_stop();

    fn __error() -> *mut i32;
}

pub(super) fn errno() -> i32 {
    unsafe { *__error() }
}

pub(super) fn set_errno(value: i32) {
    unsafe { *__error() = value }
}

pub(super) static BAD_SNAPSHOT: AtomicBool = AtomicBool::new(false);
pub(super) static STALE: AtomicBool = AtomicBool::new(false);
pub(super) static SLOW: AtomicBool = AtomicBool::new(false);
pub(super) static LATE: AtomicBool = AtomicBool::new(false);
pub(super) static HOLD: AtomicBool = AtomicBool::new(false);
pub(super) static PAUSED: AtomicBool = AtomicBool::new(false);

// Local filesystem callbacks stand in for the front end. No cloud provider
// participates. Sleeps and gates exercise delayed fetches and queued stores.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn front_save_sync_fetch(
    src: Text,
    dst: Text,
    id: *mut CloudId,
) -> i32 {
    let delayed = SLOW.swap(false, SeqCst);
    if delayed {
        thread::sleep(Duration::from_millis(80));
    }
    let result = unsafe { ss_fetch_copy(src, dst, id) };
    if delayed {
        LATE.store(true, SeqCst);
    }
    result
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn front_save_sync_store(
    src: Text,
    dst: Text,
    id: *const CloudId,
) -> i32 {
    if STALE.load(SeqCst) {
        return STORE_STALE;
    }
    if HOLD.load(SeqCst) {
        PAUSED.store(true, SeqCst);
        while HOLD.load(SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
    }
    unsafe { ss_store_conditional(src, dst, id) }
}

#[unsafe(no_mangle)]
pub(super) extern "C" fn front_save_backup_exclude(dir: Text) {
    // The fixture's only callers pass a live, NUL-terminated directory.
    let path = unsafe { CStr::from_ptr(dir) };
    assert!(std::path::Path::new(std::ffi::OsStr::from_bytes(path.to_bytes())).exists());
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_fs_snapshot_committed(src: Text, dst: Text) -> i32 {
    if BAD_SNAPSHOT.load(SeqCst) {
        set_errno(EIO);
        return -1;
    }
    let result = unsafe { ss_snapshot_committed_unlocked(src, dst) };
    if result != 0 {
        unsafe { ss_discard_snapshot(dst) };
    }
    result
}
