//! Local account registry and save paths. Derived from nxnative's
//! hle_account_users.c and account_users.h (see LICENSE and NOTICE).
use std::{
    env,
    ffi::{CStr, OsStr, OsString, c_char, c_void},
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    os::{
        fd::{FromRawFd, IntoRawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
        },
    },
    path::{Path, PathBuf},
    ptr,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

pub(crate) const SLOTS: usize = 8;
const MAX_NAME: usize = 32;
pub(crate) const UID_BASE: u64 = 0x7862_6c00_0000_0001;
pub(crate) const UID_NAMESPACE: u64 = 0x5357_4e41_5449_5645;
const DEFAULT_NAMES: [&[u8]; SLOTS] = [
    b"Player",
    b"Player 2",
    b"Player 3",
    b"Player 4",
    b"Player 5",
    b"Player 6",
    b"Player 7",
    b"Player 8",
];

#[derive(Default, Clone, Copy)]
struct Name([u8; MAX_NAME]);

impl Name {
    fn parse(raw: &[u8]) -> Option<Self> {
        if raw.is_empty()
            || raw.len() > MAX_NAME
            || raw.first() == Some(&b' ')
            || raw.last() == Some(&b' ')
            || raw.iter().any(u8::is_ascii_control)
            || str::from_utf8(raw).is_err()
        {
            return None;
        }
        let mut name = Self::default();
        name.0[..raw.len()].copy_from_slice(raw);
        Some(name)
    }

    fn bytes(&self) -> &[u8] {
        &self.0[..self.0.iter().position(|b| *b == 0).unwrap_or(MAX_NAME)]
    }

    fn present(&self) -> bool {
        self.0[0] != 0
    }
}

#[derive(Clone, Copy, Default)]
struct Registry {
    // Zero is a failed load. A missing file always starts with user 1.
    mask: u32,
    names: [Name; SLOTS],
}

fn line(raw: &str) -> Option<&str> {
    (raw.len() < 256).then(|| raw.trim_end_matches('\r'))
}

impl Registry {
    fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() >= 2048 || raw.contains(&0) {
            return None;
        }
        let mut lines = str::from_utf8(raw).ok()?.split_terminator('\n');
        let head = line(lines.next()?)?.strip_prefix("nxnative-users-")?;
        let (version, field) = head.split_at_checked(1)?;
        if !matches!(version, "1" | "2") {
            return None;
        }
        // Accept the original optional plus and base prefix, but never
        // truncate an overflowing or negative field into a valid user mask.
        let digits = field.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
        let unsigned = digits.strip_prefix('+').unwrap_or(digits);
        let hex = unsigned
            .strip_prefix("0x")
            .or_else(|| unsigned.strip_prefix("0X"))
            .unwrap_or(unsigned);
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mask = u32::from_str_radix(hex, 16).ok()?;
        if mask & 1 == 0 || mask >= (1 << SLOTS) {
            return None;
        }

        let mut names = [Name::default(); SLOTS];
        for raw in lines {
            if version != "2" {
                return None;
            }
            let [digit @ b'1'..=b'8', b' ', nick @ ..] =
                line(raw)?.strip_prefix("name ")?.as_bytes()
            else {
                return None;
            };
            let index = (digit - b'1') as usize;
            if mask & (1 << index) == 0 || names[index].present() {
                return None;
            }
            names[index] = Name::parse(nick)?;
        }
        Some(Self { mask, names })
    }

    fn read(path: &Path) -> io::Result<Self> {
        let missing = Self {
            mask: 1,
            ..Self::default()
        };
        if path.as_os_str().is_empty() {
            return Ok(missing);
        }
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(missing),
            Err(e) => return Err(e),
            Ok(meta) if !meta.is_file() || meta.len() >= 2048 => return Err(invalid()),
            _ => {}
        }
        // A raced symlink or FIFO must not redirect a read or block the host.
        const O_NONBLOCK: i32 = 4;
        const O_NOFOLLOW: i32 = 0x100;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK | O_NOFOLLOW)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid());
        }
        let mut data = Vec::with_capacity(2048);
        file.take(2048).read_to_end(&mut data)?;
        Self::parse(&data).ok_or_else(invalid)
    }

    fn persist(&self, path: &Path) -> io::Result<()> {
        let version = if self.names.iter().any(Name::present) {
            2
        } else {
            1
        };
        let mut data = Vec::with_capacity(352);
        writeln!(data, "nxnative-users-{version} {:02x}", self.mask)?;
        for (index, name) in self.names.iter().enumerate().filter(|(_, n)| n.present()) {
            write!(data, "name {} ", index + 1)?;
            data.extend_from_slice(name.bytes());
            data.push(b'\n');
        }
        // mkstemp creates a private, exclusive file on the target volume.
        // Publish neither the registry nor its cached mask on a failed write.
        unsafe extern "C" {
            fn mkstemp(template: *mut c_char) -> i32;
            fn close(fd: i32) -> i32;
        }
        let mut tmp = path.as_os_str().as_bytes().to_vec();
        tmp.extend_from_slice(b".XXXXXX\0");
        let fd = unsafe { mkstemp(tmp.as_mut_ptr().cast()) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        tmp.pop();
        let tmp = OsString::from_vec(tmp);
        let mut file = unsafe { File::from_raw_fd(fd) };
        let result = (|| {
            file.write_all(&data)?;
            file.sync_all()?;
            if unsafe { close(file.into_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

fn trim_save(mut save: &[u8]) -> &[u8] {
    while save.len() > 1 && save.last() == Some(&b'/') {
        save = &save[..save.len() - 1];
    }
    save
}

fn registry_path() -> Option<PathBuf> {
    let env = env::var_os("DM_SAVE").unwrap_or_default();
    let save = trim_save(env.as_bytes());
    if save.is_empty() {
        return Some(PathBuf::new());
    }
    if save.len() + b".users".len() >= 1024 {
        return None;
    }
    let mut path = OsStr::from_bytes(save).to_os_string();
    path.push(".users");
    Some(path.into())
}

// A cached read never waits on disk. One writer gate covers a complete
// read-modify-replace, so concurrent in-process adds cannot reuse a slot.
static DISK: Mutex<()> = Mutex::new(());
static CACHE: Mutex<Option<(PathBuf, Registry)>> = Mutex::new(None);
static BAD_USER: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn load(path: &Path) -> Registry {
    Registry::read(path).unwrap_or_else(|_| {
        let _ = writeln!(
            io::stderr(),
            "[dm] [RED] account: cannot read user registry, leaving it intact"
        );
        Registry::default()
    })
}

fn registry(force: bool) -> Registry {
    let Some(path) = registry_path() else {
        *lock(&CACHE) = None;
        return Registry::default();
    };
    if !force
        && let Some((key, users)) = lock(&CACHE).as_ref()
        && key.as_os_str() == path.as_os_str()
    {
        return *users;
    }
    let _guard = lock(&DISK);
    let users = load(&path);
    *lock(&CACHE) = Some((path, users));
    users
}

// A replacement changes the registry inode. Lock the stable parent instead,
// including on the first write when the registry does not yet exist. Darwin
// releases this advisory lock when the descriptor closes, also on process exit.
fn lock_parent(path: &Path) -> io::Result<File> {
    const O_DIRECTORY: i32 = 0x0010_0000;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(O_DIRECTORY)
        .open(parent)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut delay = Duration::from_millis(1);
    loop {
        match dir.try_lock() {
            Ok(()) => return Ok(dir),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(delay.min(remaining));
        delay = (delay * 2).min(Duration::from_millis(16));
    }
}

fn edit(change: impl FnOnce(&mut Registry) -> Option<i32>) -> i32 {
    let Some(path) = registry_path() else {
        return -1;
    };
    if path.as_os_str().is_empty() {
        return -1;
    }
    let _guard = lock(&DISK);
    let _parent = match lock_parent(&path) {
        Ok(dir) => dir,
        Err(e) => {
            *lock(&CACHE) = None;
            let _ = writeln!(
                io::stderr(),
                "[dm] [RED] account: cannot lock registry directory ({e})"
            );
            return -1;
        }
    };
    let users = load(&path);
    let mut next = users;
    let mut result = -1;
    let mut published = users;
    if users.mask != 0
        && let Some(rc) = change(&mut next)
    {
        if next.persist(&path).is_ok() {
            published = next;
            result = rc;
        } else {
            let _ = writeln!(
                io::stderr(),
                "[dm] [RED] account: could not persist user registry"
            );
        }
    }
    *lock(&CACHE) = Some((path, published));
    result
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_account_users() -> u32 {
    registry(false).mask
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_account_users_reload() -> u32 {
    registry(true).mask
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_account_users_teardown() {
    let _guard = lock(&DISK);
    *lock(&CACHE) = None;
    lock(&BAD_USER).clear();
}

/// # Safety
/// A non-null UID must address 16 readable bytes. Guest IDs can be unaligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_account_user(uid: *const c_void) -> i32 {
    if uid.is_null() {
        return -1;
    }
    let [low, high] = unsafe { uid.cast::<[u64; 2]>().read_unaligned() };
    let slot = low.wrapping_sub(UID_BASE);
    if high == UID_NAMESPACE && slot < SLOTS as u64 && dm_account_users() & (1 << slot) != 0 {
        slot as i32
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_account_create_user(user: i32) -> i32 {
    if !(1..SLOTS as i32).contains(&user) {
        return -1;
    }
    edit(|users| {
        if users.mask & (1 << user) != 0 {
            return None;
        }
        users.mask |= 1 << user;
        Some(0)
    })
}

unsafe fn optional_name(text: *const c_char) -> Option<Name> {
    if text.is_null() {
        return Some(Name::default());
    }
    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes();
    if bytes.is_empty() {
        Some(Name::default())
    } else {
        Name::parse(bytes)
    }
}

/// # Safety
/// A non-null nickname must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_account_add_user(nick: *const c_char) -> i32 {
    let Some(name) = (unsafe { optional_name(nick) }) else {
        return -1;
    };
    edit(|users| {
        let slot = (1..SLOTS).find(|i| users.mask & (1 << i) == 0)?;
        users.mask |= 1 << slot;
        users.names[slot] = name;
        Some(slot as i32)
    })
}

/// # Safety
/// A non-null nickname must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_account_set_nickname(user: i32, nick: *const c_char) -> i32 {
    if user as usize >= SLOTS {
        return -1;
    }
    let Some(name) = (unsafe { optional_name(nick) }) else {
        return -1;
    };
    edit(|users| {
        if users.mask & (1 << user) == 0 {
            return None;
        }
        users.names[user as usize] = name;
        Some(0)
    })
}

/// # Safety
/// A non-null nickname must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_account_nick_valid(nick: *const c_char) -> i32 {
    i32::from(unsafe { optional_name(nick) }.is_some_and(|n| n.present()))
}

unsafe fn copy_text(out: *mut c_char, cap: usize, text: &[u8]) {
    if !out.is_null() && cap > 0 {
        let n = text.len().min(cap - 1);
        unsafe {
            ptr::copy_nonoverlapping(text.as_ptr(), out.cast(), n);
            out.add(n).write(0);
        }
    }
}

/// # Safety
/// A non-null output must hold cap writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_account_nickname(user: i32, out: *mut c_char, cap: usize) {
    if out.is_null() || cap == 0 {
        return;
    }
    unsafe { ptr::write_bytes(out, 0, cap) };
    let index = user as usize;
    if index >= SLOTS {
        return;
    }
    if index == 0
        && let Some(nick) = env::var_os("DM_NICK").filter(|n| !n.is_empty())
    {
        unsafe { copy_text(out, cap, nick.as_bytes()) };
        return;
    }
    let name = registry(false).names[index];
    let text = if name.present() {
        name.bytes()
    } else {
        DEFAULT_NAMES[index]
    };
    unsafe { copy_text(out, cap, text) };
}

/// # Safety
/// A non-null output must hold cap writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_account_custom_nickname(
    user: i32,
    out: *mut c_char,
    cap: usize,
) -> i32 {
    let name = if (user as usize) < SLOTS {
        registry(false).names[user as usize]
    } else {
        Name::default()
    };
    unsafe { copy_text(out, cap, name.bytes()) };
    i32::from(name.present())
}

fn parse_user(text: &[u8]) -> i32 {
    match text {
        [digit @ b'1'..=b'8'] => i32::from(digit - b'1'),
        _ => -1,
    }
}

/// # Safety
/// A non-null value must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_account_parse_user_env(value: *const c_char) -> i32 {
    if value.is_null() {
        return -1;
    }
    parse_user(unsafe { CStr::from_ptr(value) }.to_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_account_preselected_user() -> i32 {
    let Some(env) = env::var_os("DM_USER").filter(|s| !s.is_empty()) else {
        return 0;
    };
    let slot = parse_user(env.as_bytes());
    let mask = dm_account_users();
    if slot >= 0 && mask & (1 << slot) != 0 {
        return slot;
    }
    let mut last = lock(&BAD_USER);
    let bytes = env.as_bytes();
    let key = &bytes[..bytes.len().min(63)];
    if *last != key {
        last.clear();
        last.extend_from_slice(key);
        let reason = if slot < 0 {
            "invalid (expected 1..8)"
        } else {
            "not registered"
        };
        let _ = writeln!(
            io::stderr(),
            "[dm] account: DM_USER is {reason}, using user 1"
        );
    }
    0
}

/// # Safety
/// A non-null save must be NUL-terminated. The non-null output must be
/// writable for cap bytes and separate from the source path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_account_save_dir(
    out: *mut c_char,
    cap: usize,
    save: *const c_char,
    user: i32,
) -> i32 {
    if out.is_null() || cap == 0 || save.is_null() || user as usize >= SLOTS {
        return -1;
    }
    let base = trim_save(unsafe { CStr::from_ptr(save) }.to_bytes());
    if base.is_empty() || base.len() >= cap {
        return -1;
    }
    unsafe { copy_text(out, cap, base) };
    if user > 0 {
        let suffix = [b'_', b'u', b's', b'e', b'r', b'1' + user as u8];
        let remaining = cap - base.len();
        unsafe { copy_text(out.add(base.len()), remaining, &suffix) };
        if remaining <= suffix.len() {
            return -1;
        }
    }
    0
}
