// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Cache snapshots, committed save mounts and per-user capacity records.
use super::*;
use crate::control_path::control_path;
use std::{
    fs,
    io::{self, Write},
    os::unix::{
        fs::FileExt,
        io::{AsRawFd, IntoRawFd},
    },
    path::PathBuf,
};

const TARGET_NOT_FOUND: u32 = 0x7d402;
const TARGET_LOCKED: u32 = 0xe02;
const INVALID_SIZE: u32 = 0x2f5c02;
const EXT_SIZE_TOO_LARGE: u32 = 0x2f6402;
const EXT_SIZE_INVALID: u32 = 0x2f6602;
const MIB: i64 = 1 << 20;
const SAVE_DEFAULT: Capacity = Capacity(512 * MIB, 256 * MIB);
const CACHE_DEFAULT: Capacity = Capacity(256 * MIB, 256 * MIB);

unsafe extern "C" {
    fn dm_account_user(uid: *const c_void) -> i32;
    fn dm_account_preselected_user() -> i32;
    fn dm_account_save_dir(out: *mut c_char, cap: usize, save: Text, user: i32) -> i32;
    fn dm_game_app_title_id() -> Text;
    fn dm_game_imports(prefix: Text) -> i32;
    fn save_store_acquire(base: Text) -> i32;
    fn save_sync_mount_user(save: Text, title: Text, user: i32, allow_choice: i32) -> i32;
    fn fclose(file: *mut c_void) -> i32;
    fn ferror(file: *mut c_void) -> i32;
    fn fopen(path: Text, mode: Text) -> *mut c_void;
    fn fscanf(file: *mut c_void, format: Text, ...) -> i32;
    fn fsync(fd: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn strerror(code: i32) -> *mut c_char;
}

fn log(message: String) {
    unsafe {
        dm_log(
            c"[dm] %.*s".as_ptr(),
            message.len() as i32,
            message.as_ptr(),
        )
    }
}

fn fatal(reason: &str) -> ! {
    log(format!("FATAL {reason}"));
    std::process::abort()
}

fn error_text(e: i32) -> String {
    unsafe { CStr::from_ptr(strerror(e)) }
        .to_string_lossy()
        .into_owned()
}

fn cache_dir(index: i32) -> Vec<u8> {
    let mut dir = envdir("DM_TEMP", "run/platform/temp");
    dir.extend_from_slice(format!("_cache{index}").as_bytes());
    dir.truncate(1099);
    dir
}

// Only canonical decimal names in 0..=65535 represent entries. Following
// symlinks here matches fstatat(..., 0) in the original directory scan.
fn scan_cache() -> Vec<u16> {
    let mut start = cache_dir(0);
    start.pop();
    let (parent, prefix) = match start.iter().rposition(|&x| x == b'/') {
        None => (Path::new("."), start.as_slice()),
        Some(i) => (path(&start[..i.max(1)]), &start[i + 1..]),
    };
    let mut indices = Vec::new();
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.map_while(Result::ok) {
            let name = entry.file_name();
            let Some(digits) = name.as_bytes().strip_prefix(prefix) else {
                continue;
            };
            if !matches!(digits, b"0" | [b'1'..=b'9', ..]) || digits.len() > 5 {
                continue;
            }
            if let Some(index) = str::from_utf8(digits)
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                && entry.path().is_dir()
            {
                if indices.try_reserve(1).is_err() {
                    break;
                }
                indices.push(index);
            }
        }
        indices.sort_unstable();
    }
    indices
}

// The ABI exposes only an ID. Each handle owns the snapshot seen on open,
// even when later calls create or delete storage.
struct CacheList {
    id: u64,
    indices: std::vec::IntoIter<u16>,
}
struct Lists {
    last: u64,
    slots: [Option<CacheList>; 16],
}
static LISTS: Mutex<Lists> = Mutex::new(Lists {
    last: 0,
    slots: [const { None }; 16],
});

pub(super) fn teardown() {
    LISTS.lock().unwrap().slots.fill_with(|| None);
}

pub(super) unsafe extern "C" fn open_cache_list(out: *mut u64) -> u32 {
    if out.is_null() {
        return FAIL;
    }
    let indices = scan_cache();
    let n = indices.len();
    let mut lists = LISTS.lock().unwrap();
    let Some(slot) = lists.slots.iter().position(Option::is_none) else {
        drop(lists);
        log("[RED] fs::OpenCacheStorageList: 16 lists open, none closed".into());
        return FAIL;
    };
    let Some(id) = lists.last.checked_add(1) else {
        return FAIL;
    };
    lists.last = id;
    lists.slots[slot] = Some(CacheList {
        id,
        indices: indices.into_iter(),
    });
    unsafe { out.write_unaligned(id) };
    drop(lists);
    log(format!("fs cache storage list: {n}"));
    0
}

pub(super) unsafe extern "C" fn read_cache_list(
    n: *mut i32,
    info: *mut c_void,
    h: u64,
    max: i32,
) -> u32 {
    if n.is_null() {
        return FAIL;
    }
    let mut lists = LISTS.lock().unwrap();
    unsafe { n.write_unaligned(0) };
    let Some(list) = lists.slots.iter_mut().flatten().find(|l| l.id == h) else {
        drop(lists);
        unsafe {
            dm_log(
                c"[dm] [RED] fs::ReadCacheStorageList: handle %#llx is no open list".as_ptr(),
                h,
            )
        };
        return FAIL;
    };
    let count = list.indices.len().min(max.max(0) as usize);
    if count != 0 && info.is_null() {
        return FAIL;
    }
    for (i, index) in list.indices.by_ref().take(count).enumerate() {
        // CacheStorageInfo starts with s32 and has 28 bytes of reserved zeros.
        let mut row = [0u8; 0x20];
        row[..4].copy_from_slice(&i32::from(index).to_le_bytes());
        unsafe { info.cast::<[u8; 0x20]>().add(i).write(row) };
    }
    unsafe { n.write_unaligned(count as i32) };
    0
}

pub(super) unsafe extern "C" fn close_cache_list(h: u64) {
    let mut lists = LISTS.lock().unwrap();
    if let Some(slot) = lists
        .slots
        .iter_mut()
        .find(|s| s.as_ref().is_some_and(|l| l.id == h))
    {
        *slot = None;
    }
}

fn control<const N: usize>(offset: u64, report_missing: bool) -> Option<[u8; N]> {
    let p = control_path();
    let mut bytes = [0; N];
    match File::open(&p) {
        Ok(file) if file.read_at(&mut bytes, offset).ok() == Some(N) => return Some(bytes),
        Ok(_) => log(format!(
            "[RED] control data: {} is too short",
            p.to_string_lossy()
        )),
        Err(_) if report_missing => log(format!(
            "[RED] control data: {} is missing",
            p.to_string_lossy()
        )),
        Err(_) => {}
    }
    None
}

// Data and journal capacities are independent. A smaller field in a record
// or in the title's maximum must never lower the corresponding base size.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Capacity(i64, i64);

impl Capacity {
    fn control(offset: u64, cache: bool) -> Option<Self> {
        let raw = control::<16>(offset, cache)?;
        let (pair, _) = raw.as_chunks::<8>();
        let value = Self(i64::from_le_bytes(pair[0]), i64::from_le_bytes(pair[1]));
        if cache {
            (value != Self(0, 0)).then_some(value)
        } else {
            value.valid_save().then_some(value)
        }
    }

    fn valid_save(self) -> bool {
        self.0 > 0 && self.1 >= 0
    }

    fn grow(self, other: Self) -> Self {
        Self(self.0.max(other.0), self.1.max(other.1))
    }

    unsafe fn report(self, size: *mut i64, journal: *mut i64) -> u32 {
        if !size.is_null() {
            unsafe { size.write_unaligned(self.0) };
        }
        if !journal.is_null() {
            unsafe { journal.write_unaligned(self.1) };
        }
        0
    }

    // Use Darwin's signed decimal conversions, including optional signs.
    // Save records must end after the pair and trailing whitespace. Legacy
    // cache records tolerate trailing fields and signed capacities.
    fn read(record: &Path, cache: bool) -> Option<Self> {
        let p = CString::new(record.as_os_str().as_bytes()).ok()?;
        let f = unsafe { fopen(p.as_ptr(), c"r".as_ptr()) };
        if f.is_null() {
            return None;
        }
        let mut pair = Self(0, 0);
        let mut extra = 0u8;
        let format = if cache { c"%lld %lld" } else { c"%lld %lld %c" };
        let ok = unsafe {
            fscanf(
                f,
                format.as_ptr(),
                &raw mut pair.0,
                &raw mut pair.1,
                &raw mut extra,
            ) == 2
                && (cache || (pair.valid_save() && ferror(f) == 0))
        };
        unsafe { fclose(f) };
        ok.then_some(pair)
    }

    // Only publish a complete record. Save records also need fsync, and
    // errors reported on close must prevent publication.
    fn persist(self, record: &Path, cache: bool) -> io::Result<()> {
        let mut temp = record.as_os_str().to_owned();
        temp.push(".tmp");
        let result = (|| {
            let mut file = File::create(&temp)?;
            file.write_all(format!("{} {}\n", self.0, self.1).as_bytes())?;
            if !cache && unsafe { fsync(file.as_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if unsafe { close(file.into_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            fs::rename(&temp, record)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

fn record_path(base: &[u8], device: bool) -> PathBuf {
    let mut name = OsStr::from_bytes(base).to_owned();
    name.push(if device { "_device.size" } else { ".size" });
    name.into()
}

pub(super) unsafe extern "C" fn create_cache(index: i32, size: i64, journal: i64) -> u32 {
    let dir = cache_dir(index);
    log(format!(
        "fs create cache storage {index} ({size} bytes, journal {journal}) → {}",
        path(&dir).display()
    ));
    if let Err(e) = mkdir(&dir)
        && e != EEXIST
    {
        log(format!(
            "[RED] fs create cache storage {index}: {}",
            error_text(e)
        ));
        return FAIL;
    }
    let record = record_path(&dir, false);
    if !record.exists()
        && let Err(e) = Capacity(size, journal).persist(&record, true)
    {
        log(format!(
            "[RED] fs cache storage {index}: cannot record its size in {} ({})",
            record.display(),
            error_text(code(e))
        ));
    }
    0
}

pub(super) unsafe extern "C" fn mount_cache(name: Text, index: i32) -> u32 {
    let dir = cache_dir(index);
    let _ = mkdir(&dir);
    mount(unsafe { bytes(name) }, &dir, MountKind::Media, &[])
}

pub(super) unsafe extern "C" fn mount_cache0(name: Text) -> u32 {
    unsafe { mount_cache(name, 0) }
}

pub(super) unsafe extern "C" fn delete_cache(index: i32) -> u32 {
    let dir = cache_dir(index);
    let _ = rm_tree(&dir);
    let _ = fs::remove_file(record_path(&dir, false));
    0
}

pub(super) unsafe extern "C" fn cache_max(index: *mut i32, size: *mut i64) -> u32 {
    let Some(raw) = control::<10>(0x3180, true) else {
        return TARGET_NOT_FOUND;
    };
    let (data, id) = raw.split_at(8);
    let capacity = i64::from_le_bytes(data.try_into().unwrap());
    let last = i32::from(u16::from_le_bytes(id.try_into().unwrap()));
    if !index.is_null() {
        unsafe { index.write_unaligned(last) };
    }
    if !size.is_null() {
        unsafe { size.write_unaligned(capacity) };
    }
    log(format!(
        "fs cache storage max: index {last}, {capacity} bytes of data and journal"
    ));
    0
}

pub(super) unsafe extern "C" fn cache_size(size: *mut i64, journal: *mut i64, index: i32) -> u32 {
    let dir = cache_dir(index);
    if !path(&dir).is_dir() {
        log(format!("fs cache storage size {index}: no such storage"));
        return TARGET_NOT_FOUND;
    }
    let (pair, source) = if let Some(pair) = Capacity::read(&record_path(&dir, false), true) {
        (pair, "its record")
    } else if let Some(pair) = Capacity::control(0x3170, true) {
        (pair, "the control data's default")
    } else {
        (CACHE_DEFAULT, "no record and no default: 256 MB")
    };
    log(format!(
        "fs cache storage size {index}: {} bytes, journal {} ({source})",
        pair.0, pair.1
    ));
    unsafe { pair.report(size, journal) }
}

pub(super) unsafe extern "C" fn free_space(out: *mut i64, _path: Text) -> u32 {
    if !out.is_null() {
        unsafe { out.write_unaligned(256 * MIB) };
    }
    0
}

// A device save has its own capacity record, but is backed up and locked
// together with the primary account. Other users own separate stores.
#[derive(Clone, Copy)]
enum Save {
    Account(i32),
    Device,
}

impl Save {
    fn user(self) -> i32 {
        match self {
            Self::Account(user) => user,
            Self::Device => 0,
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Account(_) => "account",
            Self::Device => "device",
        }
    }

    fn base(self) -> Option<CString> {
        let dir = env("DM_SAVE").filter(|p| !p.is_empty())?;
        user_save_dir(dir, self.user())
    }

    fn record(self, base: &CStr) -> PathBuf {
        record_path(base.to_bytes(), matches!(self, Self::Device))
    }

    fn initial(self) -> Option<Capacity> {
        Capacity::control(
            match self {
                Self::Account(_) => 0x3080,
                Self::Device => 0x3090,
            },
            false,
        )
    }

    fn limit(self) -> (Capacity, &'static str) {
        let initial = self.initial();
        let max = Capacity::control(
            match self {
                Self::Account(_) => 0x3148,
                Self::Device => 0x3158,
            },
            false,
        );
        match (initial, max) {
            (base, Some(max)) => (base.map_or(max, |b| b.grow(max)), "the control data's max"),
            (Some(base), None) => (base, "the control data's base size"),
            _ => (SAVE_DEFAULT, "no control data: 512 MB / 256 MB"),
        }
    }

    // Caller holds MOUNTS, the same guard used for committed snapshots.
    fn current(self, record: Option<&Path>) -> (Capacity, &'static str) {
        let (base, source) = match self.initial() {
            Some(pair) => (pair, "the control data"),
            None => (
                SAVE_DEFAULT,
                "no record and no control data: 512 MB / 256 MB",
            ),
        };
        if let Some(pair) = record.and_then(|p| Capacity::read(p, false))
            && (pair.0 > base.0 || pair.1 > base.1 || pair == base)
        {
            return (base.grow(pair), "its record");
        }
        (base, source)
    }

    unsafe fn get(self, size: *mut i64, journal: *mut i64) -> u32 {
        let record = self.base().map(|base| self.record(&base));
        let (pair, source) = {
            let _guard = MOUNTS.lock().unwrap();
            self.current(record.as_deref())
        };
        log(format!(
            "fs {} save data size: {} bytes, journal {} ({source})",
            self.kind(),
            pair.0,
            pair.1
        ));
        unsafe { pair.report(size, journal) }
    }

    fn extend(self, size: i64, journal: i64) -> u32 {
        if size < 0 || journal < 0 {
            return INVALID_SIZE;
        }
        let kind = self.kind();
        let Some(base) = self.base() else {
            log(format!(
                "[RED] fs extend {kind} save data: DM_SAVE is unset or too long, cannot record size"
            ));
            return FAIL;
        };
        let record = self.record(&base);
        // An extension can precede the first mount. Pull cloud records
        // before comparing capacities, or a local write could mask a pull.
        if let Err(e) = prepare_store(
            &base,
            self.user(),
            &format!("extend {kind} save data"),
            Access::Extend,
        ) {
            return e;
        }
        let (max, _) = self.limit();
        let guard = MOUNTS.lock().unwrap();
        let (cur, _) = self.current(Some(&record));
        let data_growth = size > cur.0;
        let journal_growth = journal > cur.1;
        // Existing records may exceed a newer title's limits. Check only
        // growing dimensions and preserve the other dimension verbatim.
        if !data_growth && !journal_growth {
            drop(guard);
            log(format!(
                "fs extend {kind} save data to {size} bytes (journal {journal}): already {} / {}",
                cur.0, cur.1
            ));
            return 0;
        }
        if (data_growth && size > max.0) || (journal_growth && journal > max.1) {
            drop(guard);
            log(format!(
                "fs extend {kind} save data ({size} bytes, journal {journal}) exceeds max ({}, {})",
                max.0, max.1
            ));
            return EXT_SIZE_TOO_LARGE;
        }
        if (data_growth && size % MIB != 0) || (journal_growth && journal % MIB != 0) {
            drop(guard);
            log(format!(
                "fs extend {kind} save data to {size} bytes (journal {journal}): not aligned to 1 MiB"
            ));
            return EXT_SIZE_INVALID;
        }
        let new = cur.grow(Capacity(size, journal));
        let result = new.persist(&record, false);
        drop(guard);
        if let Err(e) = result {
            log(format!(
                "[RED] fs {kind} save: cannot record its size in {} ({})",
                record.display(),
                error_text(code(e))
            ));
            return FAIL;
        }
        unsafe { save_sync_committed_user(self.user()) };
        log(format!(
            "fs extend {kind} save data to {} bytes (journal {})",
            new.0, new.1
        ));
        0
    }
}

fn user_save_dir(dir: Vec<u8>, user: i32) -> Option<CString> {
    let save = CString::new(dir).ok()?;
    let mut out = [0u8; 1024];
    if unsafe { dm_account_save_dir(out.as_mut_ptr().cast(), out.len(), save.as_ptr(), user) } != 0
    {
        return None;
    }
    Some(CStr::from_bytes_until_nul(&out).ok()?.to_owned())
}

// All programs of the application share program zero's cloud destination.
#[unsafe(no_mangle)]
pub(super) extern "C" fn dm_save_title() -> Text {
    unsafe { dm_game_app_title_id() }
}

enum Access {
    Extend,
    ReadOnly,
    Mount,
}

fn prepare_store(base: &CStr, user: i32, op: &str, access: Access) -> Result<(), u32> {
    let dir = base.to_string_lossy();
    match unsafe { save_store_acquire(base.as_ptr()) } {
        0 => {}
        1 => {
            log(format!(
                "[RED] fs {op}: save {dir} is in use by another process"
            ));
            return Err(TARGET_LOCKED);
        }
        _ => {
            let (object, suffix, failure) = match access {
                Access::Extend => ("", "", FAIL),
                Access::ReadOnly => ("save ", ", answered as no save data", TARGET_NOT_FOUND),
                Access::Mount => ("save ", "", FAIL),
            };
            log(format!(
                "[RED] fs {op}: cannot lock {object}{dir} (errno={}){suffix}",
                errno()
            ));
            return Err(failure);
        }
    }
    let allow_choice = user == unsafe { dm_account_preselected_user() };
    match unsafe { save_sync_mount_user(base.as_ptr(), dm_save_title(), user, allow_choice.into()) }
    {
        1 => {
            log(format!(
                "[RED] save {dir} is in use by another process: not mounted"
            ));
            Err(TARGET_LOCKED)
        }
        r if r < 0 => fatal(&format!(
            "this game's save {dir} is not whole after a pull of the cloud's save that could not be undone: not mounted (the [save-sync] lines above say where this device's save is kept; the next start tries again)"
        )),
        _ => Ok(()),
    }
}

pub(super) unsafe extern "C" fn save_size(
    size: *mut i64,
    journal: *mut i64,
    uid: *const c_void,
) -> u32 {
    let user = unsafe { dm_account_user(uid) };
    if user < 0 {
        return TARGET_NOT_FOUND;
    }
    unsafe { Save::Account(user).get(size, journal) }
}

pub(super) unsafe extern "C" fn save_size_max(size: *mut i64, journal: *mut i64) -> u32 {
    let (pair, source) = Save::Account(0).limit();
    log(format!(
        "fs save data size max: {} bytes, journal {} ({source})",
        pair.0, pair.1
    ));
    unsafe { pair.report(size, journal) }
}

pub(super) unsafe extern "C" fn device_save_size(size: *mut i64, journal: *mut i64) -> u32 {
    unsafe { Save::Device.get(size, journal) }
}

pub(super) unsafe extern "C" fn extend_save(uid: *const c_void, size: i64, journal: i64) -> u32 {
    unsafe { dm_thread_service_request() };
    let user = unsafe { dm_account_user(uid) };
    if user < 0 {
        return TARGET_NOT_FOUND;
    }
    Save::Account(user).extend(size, journal)
}

pub(super) unsafe extern "C" fn extend_device_save(size: i64, journal: i64) -> u32 {
    unsafe { dm_thread_service_request() };
    Save::Device.extend(size, journal)
}

// Save directories are materialized on the first mount.
pub(super) unsafe extern "C" fn ensure_save(_uid: *const c_void) -> u32 {
    0
}

pub(super) unsafe extern "C" fn save_existing(app: u64, uid: *const c_void) -> i32 {
    // The SDK uses zero for the calling program.
    i32::from((app == 0 || app == program_id()) && unsafe { dm_account_user(uid) } >= 0)
}

pub(super) unsafe extern "C" fn save_exists(uid: *const c_void) -> i32 {
    unsafe { save_existing(0, uid) }
}

pub(super) unsafe extern "C" fn mount_save_ro(name: Text, app: u64, uid: *const c_void) -> u32 {
    unsafe { dm_thread_service_request() };
    let user = unsafe { dm_account_user(uid) };
    let name = unsafe { bytes(name) };
    let label = String::from_utf8_lossy(name);
    if app != 0 && app != program_id() {
        log(format!(
            "[RED] fs read-only mount of another program's save data {label}: program {app:016x}, the host has none"
        ));
        return TARGET_NOT_FOUND;
    }
    if user < 0 {
        return TARGET_NOT_FOUND;
    }
    let op = format!("read-only mount of this game's save data {label}");
    let Some(dir) = env("DM_SAVE").filter(|p| !p.is_empty()) else {
        log(format!(
            "[RED] fs {op}: DM_SAVE is not set, answered as no save data"
        ));
        return TARGET_NOT_FOUND;
    };
    let Some(base) = user_save_dir(dir, user) else {
        return FAIL;
    };
    let p = path(base.to_bytes());
    // Reject a file both before and after sync. A missing directory on
    // first launch is valid, so create it after the pull.
    if p.metadata().is_ok_and(|meta| !meta.is_dir()) {
        log(format!(
            "[RED] fs {op}: the save folder {} is not a folder, answered as no save data",
            p.display()
        ));
        return TARGET_NOT_FOUND;
    }
    if let Err(e) = prepare_store(&base, user, &op, Access::ReadOnly) {
        return e;
    }
    if let Err(e) = mkdir(base.to_bytes())
        && e != EEXIST
    {
        log(format!(
            "[RED] fs {op}: cannot create the save folder {} (errno={e}), answered as no save data",
            p.display()
        ));
        return TARGET_NOT_FOUND;
    }
    if !p.is_dir() {
        log(format!(
            "[RED] fs {op}: the save folder {} is not a folder, answered as no save data",
            p.display()
        ));
        return TARGET_NOT_FOUND;
    }
    mount(name, base.to_bytes(), MountKind::SaveRo, &[])
}

fn required_save_dir() -> Vec<u8> {
    env("DM_SAVE").unwrap_or_else(|| {
        fatal("DM_SAVE is not set: point it at a writable copy of a save directory")
    })
}

pub(super) unsafe extern "C" fn mount_save(name: Text, uid: *const c_void) -> u32 {
    unsafe { dm_thread_service_request() };
    // A null UID is only used internally to mount a shared device save.
    let user = if uid.is_null() {
        0
    } else {
        unsafe { dm_account_user(uid) }
    };
    if user < 0 {
        return TARGET_NOT_FOUND;
    }
    let Some(base) = user_save_dir(required_save_dir(), user) else {
        return FAIL;
    };
    let name = unsafe { bytes(name) };
    let op = format!("mount save data {}", String::from_utf8_lossy(name));
    if let Err(e) = prepare_store(&base, user, &op, Access::Mount) {
        return e;
    }
    mount(name, base.to_bytes(), MountKind::Save(user), &[])
}

pub(super) unsafe extern "C" fn mount_device_save(name: Text) -> u32 {
    unsafe { dm_thread_service_request() };
    if unsafe { dm_game_imports(c"_ZN2nn2fs13MountSaveData".as_ptr()) } == 0 {
        return unsafe { mount_save(name, std::ptr::null()) };
    }
    // Titles that use both save types need two independent transactions.
    // The primary lock and cloud sync still cover both directories.
    let mut dir = required_save_dir();
    dir.truncate(1023);
    while dir.len() > 1 && dir.last() == Some(&b'/') {
        dir.pop();
    }
    let Ok(base) = CString::new(dir) else {
        return FAIL;
    };
    let name = unsafe { bytes(name) };
    let op = format!("mount device save data {}", String::from_utf8_lossy(name));
    if let Err(e) = prepare_store(&base, 0, &op, Access::Mount) {
        return e;
    }
    let mut dir = base.into_bytes();
    dir.extend_from_slice(b"_device");
    if dir.len() >= 1024 {
        return FAIL;
    }
    mount(name, &dir, MountKind::Save(0), &[])
}

pub(super) unsafe extern "C" fn restore_flag(out: *mut u8, _name: Text) -> u32 {
    // The host never marks a save as restored from a backup.
    if out.is_null() {
        return FAIL;
    }
    unsafe { out.write(0) };
    0
}
