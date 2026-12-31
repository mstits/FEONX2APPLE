// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Transactional Mac save sync, derived from nxnative dm/host/save_sync.c.
//! Keep DMSYNC1 and the .sync, .pull and .hash files interoperable with
//! existing saves. Cloud I/O goes through the Mac file coordinator.
use crate::save_location::{
    CloudId, front_save_backup_exclude, front_save_sync_fetch, front_save_sync_store,
};
use std::{
    cell::UnsafeCell,
    env,
    ffi::{CStr, CString, OsStr, OsString, c_char, c_void},
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Error, ErrorKind, Read, Result, Seek, Write},
    os::{
        fd::{AsRawFd, IntoRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    ptr,
    sync::{
        Condvar, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{Builder, JoinHandle},
    time::{Duration, Instant},
};

type Text = *const c_char;
const MAX: usize = 1024;
const USERS: usize = 8;
const FETCH: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_secs(3);
const GUEST: Text = c"org.d2rmobile.guest-name".as_ptr();
const EIO: i32 = 5;
const EINVAL: i32 = 22;
const EAGAIN: i32 = 35;
const ENAMETOOLONG: i32 = 63;
const ENOATTR: i32 = 93;
const ENOTSUP: i32 = 45;
const NOFOLLOW: i32 = 0x100;
const SWAP: u32 = 2;
const EXCL: u32 = 4;
const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
const LOCK_UN: i32 = 8;
const CHUNK: usize = 65536;
const HEADER: usize = 144;
const MAGIC: &[u8; 8] = b"DMSYNC1\n";
const END: &[u8; 8] = b"DMSYNCE\n";
const FOLDERS: [&str; 2] = ["save", "save_device"];
const SIZES: [&str; 2] = ["save.size", "save_device.size"];
const SUFFIXES: [&str; 4] = ["", "_device", ".size", "_device.size"];
const START_BUDGET: u64 = 256 << 20;
const KEEP: usize = 10;
static SEQUENCE: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" {
    fn dm_fs_snapshot_committed(save: Text, snap: Text) -> i32;
    fn __error() -> *mut i32;
    fn close(fd: i32) -> i32;
    fn fsync(fd: i32) -> i32;
    fn flock(fd: i32, op: i32) -> i32;
    fn clonefile(src: Text, dst: Text, flags: u32) -> i32;
    fn renamex_np(old: Text, new: Text, flags: u32) -> i32;
    fn getxattr(path: Text, key: Text, out: *mut c_void, n: usize, pos: u32, options: i32)
    -> isize;
    fn setxattr(
        path: Text,
        key: Text,
        input: *const c_void,
        n: usize,
        pos: u32,
        options: i32,
    ) -> i32;
    fn futimens(fd: i32, times: *const i64) -> i32;
    fn sysctlbyname(
        name: Text,
        buffer: *mut c_void,
        len: *mut usize,
        new: *mut c_void,
        new_len: usize,
    ) -> i32;
    fn time(now: *mut i64) -> i64;
    fn localtime_r(now: *const i64, out: *mut c_void) -> *mut c_void;
    fn strftime(dst: *mut c_char, cap: usize, fmt: Text, time: *const c_void) -> usize;
    fn CC_SHA256_Init(ctx: *mut Hash) -> i32;
    fn CC_SHA256_Update(ctx: *mut Hash, data: *const c_void, len: u32) -> i32;
    fn CC_SHA256_Final(digest: *mut u8, ctx: *mut Hash) -> i32;
    fn pthread_mutex_lock(m: *mut c_void) -> i32;
    fn pthread_mutex_unlock(m: *mut c_void) -> i32;
    fn pthread_atfork(pre: extern "C" fn(), parent: extern "C" fn(), child: extern "C" fn())
    -> i32;
}

macro_rules! warn {
    ($($arg:tt)*) => { let _=writeln!(io::stderr(),"[dm] [RED] save sync: {}",format_args!($($arg)*)); }
}
macro_rules! log {
    ($($arg:tt)*) => { let _=writeln!(io::stderr(),"[dm] save sync: {}",format_args!($($arg)*)); }
}
fn error(code: i32) -> Error {
    Error::from_raw_os_error(code)
}
fn failed(e: Error) -> i32 {
    unsafe {
        *__error() = e.raw_os_error().unwrap_or(EIO);
    }
    -1
}
fn check(status: i32) -> Result<()> {
    if status < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}
fn done(result: Result<()>) -> i32 {
    result.map_or_else(failed, |_| 0)
}
fn bytes(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())]
}
// The C caller keeps its NUL-terminated strings alive until the call returns.
// Own paths before passing them to any asynchronous worker.
unsafe fn text<'a>(s: Text) -> &'a [u8] {
    if s.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(s) }.to_bytes()
    }
}
unsafe fn path<'a>(s: Text) -> Result<&'a Path> {
    let b = unsafe { text(s) };
    if b.is_empty() {
        return Err(error(EINVAL));
    }
    Ok(Path::new(OsStr::from_bytes(b)))
}
fn trimmed(p: &Path) -> &Path {
    let mut s = p.as_os_str().as_bytes();
    while s.len() > 1 && s.ends_with(b"/") {
        s = &s[..s.len() - 1];
    }
    Path::new(OsStr::from_bytes(s))
}
fn cpath(p: &Path) -> Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| error(EINVAL))
}
fn checked(p: PathBuf) -> Result<PathBuf> {
    if p.as_os_str().len() >= MAX {
        Err(error(ENAMETOOLONG))
    } else {
        Ok(p)
    }
}
fn suffix(path: &Path, ext: &str) -> Result<PathBuf> {
    let mut s = path.as_os_str().to_owned();
    s.push(ext);
    checked(s.into())
}
fn unique(ext: &str) -> String {
    format!(
        "{}-{}.{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ext
    )
}
fn rename(a: &Path, b: &Path, flags: u32) -> Result<()> {
    unsafe { check(renamex_np(cpath(a)?.as_ptr(), cpath(b)?.as_ptr(), flags)) }
}
fn optional<T>(value: Result<T>) -> Result<Option<T>> {
    match value {
        Ok(x) => Ok(Some(x)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn mkdirs(p: &Path) -> Result<()> {
    DirBuilder::new().recursive(true).mode(0o755).create(p)
}
fn rm(p: &Path) -> Result<()> {
    if let Some(m) = optional(p.symlink_metadata())? {
        if m.is_dir() {
            fs::remove_dir_all(p)?
        } else {
            fs::remove_file(p)?
        }
    }
    Ok(())
}
fn has_entries(dir: &Path) -> Result<bool> {
    if let Some(list) = optional(dir.read_dir())? {
        for e in list {
            if e?.file_name() != ".DS_Store" {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn names(dir: &Path) -> Result<Vec<OsString>> {
    let mut v = dir
        .read_dir()?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<Result<Vec<_>>>()?;
    v.sort_unstable();
    Ok(v)
}
fn create(p: &Path, fresh: bool) -> Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .create_new(fresh)
        .truncate(!fresh)
        .mode(0o644)
        .custom_flags(NOFOLLOW)
        .open(p)
}
fn sync(f: &File) -> Result<()> {
    unsafe { check(fsync(f.as_raw_fd())) }
}
fn finish(f: File) -> Result<()> {
    unsafe { check(close(f.into_raw_fd())) }
}
fn replace(path: &Path, data: &[u8], journal: bool) -> Result<()> {
    let temp = suffix(path, ".tmp")?;
    let mut f = create(&temp, false)?;
    let r = (|| {
        f.write_all(data)?;
        if journal {
            sync(&f)?;
        }
        finish(f)?;
        fs::rename(&temp, path)?;
        if journal
            && let Some(dir) = path.parent()
            && let Ok(d) = File::open(dir)
        {
            let _ = sync(&d);
        }
        Ok(())
    })();
    if r.is_err() {
        let _ = fs::remove_file(temp);
    }
    r
}

#[repr(C)]
pub(crate) struct Meta {
    hash: [u8; 33],
    saved: i64,
    title: [u8; 24],
    device: [u8; 64],
    files: i32,
    size: i64,
}
const _: () = assert!(size_of::<Meta>() == 152 && size_of::<CloudId>() == 48);
impl Meta {
    fn empty() -> Self {
        Self {
            hash: [0; 33],
            saved: 0,
            title: [0; 24],
            device: [0; 64],
            files: 0,
            size: 0,
        }
    }
    fn hash(&self) -> &[u8] {
        bytes(&self.hash)
    }
    fn model(&self) -> &[u8] {
        bytes(&self.device)
    }
    fn add_file(&mut self, len: u64) {
        self.files = self.files.saturating_add(1);
        self.size = self.size.saturating_add(len as i64);
    }
}
fn upper(title: &[u8]) -> Vec<u8> {
    title[..title.len().min(23)].to_ascii_uppercase()
}
fn model() -> [u8; 64] {
    let mut dev = [0; 64];
    let mut n = dev.len();
    if unsafe {
        sysctlbyname(
            c"hw.model".as_ptr(),
            dev.as_mut_ptr().cast(),
            &mut n,
            ptr::null_mut(),
            0,
        )
    } != 0
        || dev[0] == 0
    {
        dev = [0; 64];
        dev[..7].copy_from_slice(b"unknown");
    }
    dev[63] = 0;
    dev
}

// CommonCrypto's CC_SHA256_CTX (count[2], hash[8], wbuf[16]). Only
// entry headers through size, path, guest name and payload are hashed.
#[repr(C)]
struct Hash([u32; 26]);
impl Hash {
    fn new() -> Self {
        let mut h = Self([0; 26]);
        unsafe {
            CC_SHA256_Init(&mut h);
        };
        h
    }
    fn add(&mut self, b: &[u8]) {
        unsafe {
            CC_SHA256_Update(self, b.as_ptr().cast(), b.len() as u32);
        }
    }
    fn finish(mut self, m: &mut Meta) {
        const HEX: &[u8] = b"0123456789abcdef";
        let mut raw = [0u8; 32];
        unsafe {
            CC_SHA256_Final(raw.as_mut_ptr(), &mut self);
        }
        for (p, b) in m.hash.as_chunks_mut::<2>().0.iter_mut().zip(raw) {
            p.copy_from_slice(&[HEX[(b >> 4) as usize], HEX[(b & 15) as usize]]);
        }
        if m.files == 0 {
            m.hash[0] = 0;
        }
    }
}

fn spaced(b: u8) -> bool {
    b == b' ' || (9..=13).contains(&b)
}
fn capacity(raw: &[u8]) -> Option<(i64, i64)> {
    if raw.len() >= 128 {
        return None;
    }
    let mut fields = raw.split(|&b| spaced(b)).filter(|f| !f.is_empty());
    let mut number = || {
        std::str::from_utf8(fields.next()?)
            .ok()?
            .parse::<i64>()
            .ok()
    };
    let pair = (number()?, number()?);
    (pair.0 > 0 && pair.1 >= 0 && fields.next().is_none()).then_some(pair)
}
fn buffer() -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(CHUNK).map_err(|_| error(12))?;
    buf.resize(CHUNK, 0);
    Ok(buf)
}
struct Pack<'a> {
    out: &'a mut dyn Write,
    meta: Meta,
    count: u32,
    hash: Hash,
    buf: Vec<u8>,
}
impl Pack<'_> {
    fn header(&mut self, kind: u8, path: &[u8], guest: &[u8], size: u64, mt: i64) -> Result<()> {
        let mut h = [0u8; 24];
        h[0] = kind;
        h[2..4].copy_from_slice(&(path.len() as u16).to_le_bytes());
        h[4..6].copy_from_slice(&(guest.len() as u16).to_le_bytes());
        h[8..16].copy_from_slice(&size.to_le_bytes());
        h[16..].copy_from_slice(&mt.to_le_bytes());
        self.hash.add(&h[..16]);
        self.out.write_all(&h)?;
        for b in [path, guest] {
            self.hash.add(b);
            self.out.write_all(b)?;
        }
        self.count = self.count.checked_add(1).ok_or_else(|| error(EINVAL))?;
        if kind != 1 {
            self.meta.saved = self.meta.saved.max(mt);
        }
        Ok(())
    }
    fn entry(&mut self, path: &Path, rel: &Path, m: &Metadata) -> Result<()> {
        let mut guest = [0u8; 1024];
        let n = unsafe {
            getxattr(
                cpath(path)?.as_ptr(),
                GUEST,
                guest.as_mut_ptr().cast(),
                guest.len(),
                0,
                1,
            )
        };
        let len = if n < 0 {
            let e = Error::last_os_error();
            if e.raw_os_error() != Some(ENOATTR) {
                return Err(e);
            }
            0
        } else {
            n as usize
        };
        let mut left = if m.is_file() { m.len() } else { 0 };
        self.header(
            if m.is_file() { 2 } else { 1 },
            rel.as_os_str().as_bytes(),
            &guest[..len],
            left,
            m.mtime(),
        )?;
        if m.is_file() {
            let mut f = File::open(path)?;
            while left != 0 {
                let n = CHUNK.min(left as usize);
                let buf = &mut self.buf[..n];
                f.read_exact(buf)?;
                self.hash.add(buf);
                self.out.write_all(buf)?;
                left -= n as u64;
            }
            self.meta.add_file(m.len());
        }
        Ok(())
    }
    fn tree(&mut self, root: PathBuf, prefix: &str) -> Result<()> {
        // An explicit work list avoids deep recursion on the host stack.
        let mut stack = Vec::new();
        let push = |abs: &Path, rel: &Path, stack: &mut Vec<(PathBuf, PathBuf)>| -> Result<()> {
            for name in names(abs)?.into_iter().rev() {
                if name != ".DS_Store" {
                    stack.push((checked(abs.join(&name))?, checked(rel.join(name))?));
                }
            }
            Ok(())
        };
        push(&root, Path::new(prefix), &mut stack)?;
        while let Some((abs, rel)) = stack.pop() {
            let m = abs.symlink_metadata()?;
            if m.is_file() || m.is_dir() {
                self.entry(&abs, &rel, &m)?;
            }
            if m.is_dir() {
                push(&abs, &rel, &mut stack)?;
            }
        }
        Ok(())
    }
    fn record(&mut self, p: &Path, name: &str) -> Result<()> {
        let Some(m) = optional(p.symlink_metadata())? else {
            return Ok(());
        };
        if !m.is_file() {
            return Ok(());
        }
        let Some(f) = optional(File::open(p))? else {
            return Ok(());
        };
        let mut raw = Vec::new();
        f.take(128).read_to_end(&mut raw)?;
        if let Some((size, journal)) = capacity(&raw) {
            let canon = format!("{size} {journal}\n");
            self.header(3, name.as_bytes(), &[], canon.len() as u64, m.mtime())?;
            self.hash.add(canon.as_bytes());
            self.out.write_all(canon.as_bytes())?;
        }
        Ok(())
    }
}
fn pack(save: &Path, n: usize, out: &mut dyn Write) -> Result<(Meta, u32)> {
    let mut k = Pack {
        out,
        meta: Meta::empty(),
        count: 0,
        hash: Hash::new(),
        buf: buffer()?,
    };
    for i in 0..n {
        let dir = suffix(save, SUFFIXES[i])?;
        if has_entries(&dir)? {
            k.tree(dir, FOLDERS[i])?;
        }
    }
    if k.meta.files > 0 {
        for i in 0..n {
            k.record(&suffix(save, SUFFIXES[i + 2])?, SIZES[i])?;
        }
    }
    k.hash.finish(&mut k.meta);
    Ok((k.meta, k.count))
}
fn scan(save: &Path, n: usize) -> Result<Meta> {
    pack(save, n, &mut io::sink()).map(|v| v.0)
}
fn archive(save: &Path, n: usize, title: &[u8], dest: &Path) -> Result<Meta> {
    let mut out = BufWriter::new(create(dest, false)?);
    let result = (|| {
        let mut h = [0u8; HEADER];
        out.write_all(&h)?;
        let (mut meta, count) = pack(save, n, &mut out)?;
        out.write_all(END)?;
        let title = upper(title);
        meta.title[..title.len()].copy_from_slice(&title);
        meta.device = model();
        h[..8].copy_from_slice(MAGIC);
        h[8..12].copy_from_slice(&1u32.to_le_bytes());
        h[12..16].copy_from_slice(&count.to_le_bytes());
        h[16..16 + meta.hash().len()].copy_from_slice(meta.hash());
        h[48..56].copy_from_slice(&meta.saved.to_le_bytes());
        h[56..80].copy_from_slice(&meta.title);
        h[80..].copy_from_slice(&meta.device);
        out.rewind()?;
        out.write_all(&h)?;
        let f = out.into_inner().map_err(|e| e.into_error())?;
        sync(&f)?;
        finish(f)?;
        Ok(meta)
    })();
    if result.is_err() {
        let _ = fs::remove_file(dest);
    }
    result
}

// A malformed save can be replaced after retaining its bytes. I/O trouble,
// extraction failures and unknown versions never justify that decision.
#[derive(Debug)]
enum ReadFailure {
    Malformed,
    Unavailable(Error),
}
impl From<Error> for ReadFailure {
    fn from(e: Error) -> Self {
        Self::Unavailable(e)
    }
}
impl ReadFailure {
    fn error(self) -> Error {
        match self {
            Self::Malformed => error(EINVAL),
            Self::Unavailable(e) => e,
        }
    }
}
type Verified<T> = std::result::Result<T, ReadFailure>;
fn take(f: &mut impl Read, buf: &mut [u8]) -> Verified<()> {
    f.read_exact(buf).map_err(|e| {
        if e.kind() == ErrorKind::UnexpectedEof {
            ReadFailure::Malformed
        } else {
            e.into()
        }
    })
}
fn valid_path(path: &[u8]) -> bool {
    (path.starts_with(b"save/") || path.starts_with(b"save_device/"))
        && path
            .split(|&b| b == b'/')
            .all(|p| !matches!(p, b"" | b"." | b".."))
}
fn extract(into: &Path, name: &[u8], folder: bool, guest: &[u8]) -> Result<Option<File>> {
    let rel = Path::new(OsStr::from_bytes(name));
    let dest = checked(into.join(rel))?;
    mkdirs(into)?;
    let mut dir = into.to_owned();
    for part in if folder {
        rel
    } else {
        rel.parent().unwrap_or(Path::new(""))
    } {
        dir.push(part);
        match DirBuilder::new().mode(0o755).create(&dir) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists && dir.symlink_metadata()?.is_dir() => {}
            r => r?,
        }
    }
    let f = if folder {
        None
    } else {
        Some(create(&dest, true)?)
    };
    if !guest.is_empty() {
        unsafe {
            check(setxattr(
                cpath(&dest)?.as_ptr(),
                GUEST,
                guest.as_ptr().cast(),
                guest.len(),
                0,
                1,
            ))?;
        }
    }
    Ok(f)
}
fn verify(file: &Path, into: Option<&Path>) -> Verified<Meta> {
    use ReadFailure::Malformed;
    let mut f = BufReader::new(File::open(file)?);
    let mut header = [0; HEADER];
    take(&mut f, &mut header)?;
    if &header[..8] != MAGIC {
        return Err(Malformed);
    }
    if header[8..12] != 1u32.to_le_bytes() {
        return Err(error(ENOTSUP).into());
    }
    let count = u32::from_le_bytes(header[12..16].try_into().unwrap());
    let mut m = Meta::empty();
    m.saved = i64::from_le_bytes(header[48..56].try_into().unwrap());
    m.title[..23].copy_from_slice(&header[56..79]);
    m.device[..63].copy_from_slice(&header[80..143]);
    let mut seen = [false; 2];
    let mut buf = buffer()?;
    let mut hash = Hash::new();
    for _ in 0..count {
        let mut h = [0u8; 24];
        take(&mut f, &mut h)?;
        let pl = u16::from_le_bytes([h[2], h[3]]) as usize;
        let gl = u16::from_le_bytes([h[4], h[5]]) as usize;
        let size = u64::from_le_bytes(h[8..16].try_into().unwrap());
        let mt = i64::from_le_bytes(h[16..].try_into().unwrap());
        let kind = h[0];
        if !(1..MAX).contains(&pl)
            || gl > 1024
            || !(1..=3).contains(&kind)
            || kind == 1 && size != 0
            || kind == 3 && (gl != 0 || !(1..128).contains(&size))
        {
            return Err(Malformed);
        }
        let mut names = [0; MAX + 1024];
        take(&mut f, &mut names[..pl + gl])?;
        let (name, guest) = names[..pl + gl].split_at(pl);
        if name.contains(&0) {
            return Err(Malformed);
        }
        if kind == 3 {
            let i = SIZES
                .iter()
                .position(|s| s.as_bytes() == name)
                .ok_or(Malformed)?;
            if seen[i] {
                return Err(Malformed);
            }
            seen[i] = true;
            let data = &mut buf[..size as usize];
            take(&mut f, data)?;
            capacity(data).ok_or(Malformed)?;
        } else if !valid_path(name) {
            return Err(Malformed);
        }
        hash.add(&h[..16]);
        hash.add(name);
        hash.add(guest);
        let mut file = match into {
            Some(p) => extract(p, name, kind == 1, guest)?,
            None => None,
        };
        let mut left = size;
        while left > 0 {
            let len = CHUNK.min(left as usize);
            let data = &mut buf[..len];
            if kind != 3 {
                take(&mut f, data)?;
            }
            hash.add(data);
            if let Some(dst) = &mut file {
                dst.write_all(data)?;
            }
            left -= len as u64;
        }
        if let Some(dst) = file {
            unsafe {
                futimens(dst.as_raw_fd(), [mt, 0, mt, 0].as_ptr());
            }
            finish(dst)?;
        }
        if kind == 2 {
            m.add_file(size);
        }
    }
    if m.files == 0 && seen.contains(&true) {
        return Err(Malformed);
    }
    let mut end = [0; 8];
    take(&mut f, &mut end)?;
    if &end != END || !f.fill_buf()?.is_empty() {
        return Err(Malformed);
    }
    hash.finish(&mut m);
    if m.hash() != bytes(&header[16..48]) {
        return Err(Malformed);
    }
    Ok(m)
}
unsafe fn output(m: *mut Meta, op: impl FnOnce() -> Verified<Meta>) -> i32 {
    if m.is_null() {
        return failed(error(EINVAL));
    }
    unsafe {
        m.write(Meta::empty());
    }
    match op() {
        Ok(v) => {
            unsafe { m.write(v) };
            0
        }
        Err(ReadFailure::Malformed) => 1,
        Err(ReadFailure::Unavailable(e)) => failed(e),
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_scan(save: Text, m: *mut Meta) -> i32 {
    unsafe { output(m, || Ok(scan(path(save)?, 2)?)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_pack(save: Text, title: Text, out: Text, m: *mut Meta) -> i32 {
    unsafe { output(m, || Ok(archive(path(save)?, 2, text(title), path(out)?)?)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_read(bundle: Text, into: Text, m: *mut Meta) -> i32 {
    unsafe {
        output(m, || {
            verify(
                path(bundle)?,
                if into.is_null() {
                    None
                } else {
                    Some(path(into)?)
                },
            )
        })
    }
}

#[repr(i32)]
#[derive(Copy, Clone, PartialEq)]
enum Way {
    Keep,
    Pull,
    Push,
    Ask,
}
fn decide(local: &[u8], base: &[u8], remote: &[u8], lt: i64, rt: i64, ask: bool) -> (Way, bool) {
    if local == remote {
        return (Way::Keep, false);
    }
    if remote.is_empty() {
        let both = !base.is_empty();
        return (if both && ask { Way::Ask } else { Way::Push }, both);
    }
    if local.is_empty() || local == base {
        return (Way::Pull, false);
    }
    if remote == base {
        return (Way::Push, false);
    }
    (
        if ask {
            Way::Ask
        } else if rt > lt {
            Way::Pull
        } else {
            Way::Push
        },
        true,
    )
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_decide(
    local: Text,
    base: Text,
    remote: Text,
    lt: i64,
    rt: i64,
    ask: i32,
    both: *mut i32,
) -> i32 {
    let (way, conflict) =
        unsafe { decide(text(local), text(base), text(remote), lt, rt, ask != 0) };
    if !both.is_null() {
        unsafe {
            both.write(conflict.into());
        }
    }
    way as i32
}

fn valid_hash(h: &[u8]) -> bool {
    h.len() == 32
        && h.iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}
#[derive(PartialEq)]
enum Choice {
    Auto,
    Ask,
    Offline,
    Select(Way, Vec<u8>),
}
fn choice(allow: bool) -> Choice {
    let Some(v) = env::var_os("DM_SAVE_SYNC_CHOICE") else {
        return Choice::Auto;
    };
    let s = v.as_bytes();
    if s == b"offline" {
        return Choice::Offline;
    }
    if !allow || s.is_empty() {
        return Choice::Auto;
    }
    if s == b"ask" {
        return Choice::Ask;
    }
    if s == b"local:none" {
        return Choice::Select(Way::Push, Vec::new());
    }
    for (kind, way) in [(b"local:", Way::Push), (b"cloud:", Way::Pull)] {
        if let Some(h) = s.strip_prefix(kind)
            && valid_hash(h)
        {
            return Choice::Select(way, h.to_vec());
        }
    }
    warn!("invalid DM_SAVE_SYNC_CHOICE, using the newer save");
    Choice::Auto
}

fn cloud_path(folder: Option<&Path>, title: &[u8], user: usize) -> Option<PathBuf> {
    let var = env::var_os("DM_SAVE_SYNC");
    let dir = folder.or_else(|| var.as_deref().map(Path::new))?;
    let mut dir = match dir.as_os_str().as_bytes() {
        b"" | b"0" => return None,
        b"icloud" => {
            let drive = PathBuf::from(env::var_os("HOME")?)
                .join("Library/Mobile Documents/com~apple~CloudDocs");
            if let Err(e) = drive.metadata() {
                log!("off, iCloud Drive is unavailable ({e})");
                return None;
            }
            drive.join("nxnative Saves")
        }
        _ => trimmed(dir).to_owned(),
    };
    let id = upper(title);
    if id.is_empty() || id.contains(&b'/') || matches!(id.as_slice(), b"." | b"..") {
        return None;
    }
    if !dir
        .file_name()
        .is_some_and(|f| f.as_bytes().eq_ignore_ascii_case(&id))
    {
        dir.push(OsStr::from_bytes(&id));
    }
    dir.push(if user == 0 {
        "save.dmsync".into()
    } else {
        format!("save_user{}.dmsync", user + 1)
    });
    checked(dir).ok()
}
fn encoded_cloud(cloud: &Path) -> Result<Vec<u8>> {
    let mut tail = Vec::new();
    let mut prefix = cloud;
    let mut full = loop {
        if prefix.as_os_str().is_empty() {
            break fs::canonicalize(".")?;
        }
        if let Ok(real) = prefix.canonicalize() {
            break real;
        }
        tail.push(
            prefix
                .components()
                .next_back()
                .ok_or_else(|| error(EINVAL))?,
        );
        prefix = prefix.parent().ok_or_else(|| error(EINVAL))?;
    };
    for component in tail.into_iter().rev() {
        match component {
            Component::Normal(name) => full.push(name),
            Component::ParentDir => {
                full.pop();
            }
            _ => (),
        }
    }
    let mut encoded = Vec::new();
    for &b in checked(full)?.as_os_str().as_bytes() {
        match b {
            b'%' | b'\t' | b'\n' | b'\r' => write!(encoded, "%{b:02X}")?,
            _ => encoded.push(b),
        }
    }
    Ok(encoded)
}
#[derive(Clone)]
struct Target {
    save: PathBuf,
    cloud: PathBuf,
    title: Vec<u8>,
    user: usize,
}
impl Target {
    fn folders(&self) -> usize {
        folders(self.user)
    }
    fn fields(&self) -> Result<[Vec<u8>; 3]> {
        let id = upper(&self.title);
        if id.is_empty() || id.iter().any(|b| b"/\t\n\r".contains(b)) {
            return Err(error(EINVAL));
        }
        Ok([
            encoded_cloud(&self.cloud)?,
            id,
            self.user.to_string().into_bytes(),
        ])
    }
    fn base(&self) -> Vec<u8> {
        self.history().unwrap_or_default()
    }
    fn history(&self) -> Result<Vec<u8>> {
        let fields = self.fields()?;
        let mut found = Vec::new();
        let mut seen = 0u8;
        let f = File::open(suffix(&self.save, ".sync")?)?;
        let mut reader = BufReader::new(f);
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader
                .by_ref()
                .take((MAX * 3 + 31) as u64)
                .read_until(b'\n', &mut line)?
                == 0
            {
                break;
            }
            if (line.len() == MAX * 3 + 31 && !line.ends_with(b"\n")) || line.contains(&0) {
                return Err(error(EINVAL));
            }
            let l = line.strip_suffix(b"\n").unwrap_or(&line);
            let Some(pos) = l.iter().position(|&b| b == b'\t') else {
                continue;
            };
            let Some(index) = [b"base".as_slice(), b"cloud", b"title", b"user"]
                .iter()
                .position(|&k| k == &l[..pos])
            else {
                continue;
            };
            let val = &l[pos + 1..];
            if seen & (1 << index) != 0 {
                return Err(error(EINVAL));
            }
            if index == 0 && valid_hash(val) {
                found = val.to_vec();
            } else if index == 0 || fields[index - 1] != val {
                return Err(error(EINVAL));
            }
            seen |= 1 << index;
        }
        if seen != 15 {
            found.clear();
        }
        Ok(found)
    }
    fn record(&self, hash: &[u8]) {
        let r = (|| {
            let [cloud, title, user] = self.fields()?;
            let mut data=b"# save sync (dm/host/save_sync.h): the save last known to be the same here and in the cloud\nbase\t".to_vec();
            data.extend(hash);
            data.extend(b"\ncloud\t");
            data.extend(cloud);
            data.extend(b"\ntitle\t");
            data.extend(title);
            data.extend(b"\nuser\t");
            data.extend(user);
            data.push(b'\n');
            replace(&suffix(&self.save, ".sync")?, &data, false)
        })();
        if let Err(e) = r {
            warn!("cannot record sync history ({e})");
        }
    }
}
fn folders(user: usize) -> usize {
    if user == 0 { 2 } else { 1 }
}

// A snapshot is made while the host owns its path and mount locks. Do
// not hash or discard partial destinations before the caller unlocks.
fn components(n: usize) -> impl Iterator<Item = usize> {
    (0..n).chain(2..2 + n)
}
fn snapshot(save: &Path, to: &Path, n: usize) -> Result<()> {
    for i in components(n) {
        let src = suffix(save, SUFFIXES[i])?;
        let dst = suffix(to, SUFFIXES[i])?;
        let present = if i < 2 {
            has_entries(&src)?
        } else {
            optional(src.symlink_metadata())?.is_some_and(|m| m.is_file())
        };
        if present {
            unsafe {
                check(clonefile(cpath(&src)?.as_ptr(), cpath(&dst)?.as_ptr(), 0))?;
            }
        }
    }
    Ok(())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_snapshot_committed_unlocked(save: Text, snap: Text) -> i32 {
    done(unsafe { path(save).and_then(|p| snapshot(p, path(snap)?, 2)) })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_discard_snapshot(snap: Text) {
    let saved = unsafe { *__error() };
    if let Ok(p) = unsafe { path(snap) } {
        for (i, s) in SUFFIXES.iter().enumerate() {
            if let Ok(dest) = suffix(p, s) {
                let _ = if i < 2 {
                    rm(&dest)
                } else {
                    fs::remove_file(dest)
                };
            }
        }
    }
    unsafe {
        *__error() = saved;
    }
}

fn stamp() -> Result<String> {
    let mut out = [0u8; 32];
    let mut tm = [0u64; 7];
    unsafe {
        let now = time(ptr::null_mut());
        let t = localtime_r(&now, tm.as_mut_ptr().cast());
        if t.is_null()
            || strftime(
                out.as_mut_ptr().cast(),
                out.len(),
                c"%Y-%m-%d %H.%M.%S".as_ptr(),
                t,
            ) != 19
        {
            return Err(error(EINVAL));
        }
    }
    Ok(String::from_utf8_lossy(&out[..19]).into_owned())
}
fn backup_index(name: &OsStr, side: &str) -> Option<u64> {
    let b = name.as_bytes();
    let stamp = b.get(..20)?;
    if !stamp.iter().zip(b"0000-00-00 00.00.00 ").all(|(v, c)| {
        if *c == b'0' {
            v.is_ascii_digit()
        } else {
            v == c
        }
    }) {
        return None;
    }
    let tail = b[20..].strip_prefix(side.as_bytes())?;
    if tail.is_empty() {
        return Some(1);
    }
    let num = tail.strip_prefix(b" ")?;
    if num.is_empty() || !num.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(std::str::from_utf8(num).ok()?.parse().unwrap_or(u64::MAX))
}
fn backups(dir: &Path, side: &str) -> Vec<(OsString, u64)> {
    let mut list: Vec<_> = names(dir)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| backup_index(&s, side).map(|n| (s, n)))
        .collect();
    list.sort_unstable_by(|(a, i), (b, j)| {
        a.as_bytes()[..19]
            .cmp(&b.as_bytes()[..19])
            .then(i.cmp(j))
            .then(a.cmp(b))
    });
    list
}
fn clean_stages(save: &Path) {
    if let Ok(dir) = suffix(save, "-backups")
        && let Ok(list) = names(&dir)
    {
        for name in list {
            let s = name.as_bytes();
            if (s.starts_with(b".cloud-stage.") || s.starts_with(b".start-stage."))
                && let Err(e) = rm(&dir.join(name))
            {
                warn!("removing old backup staging failed ({e})");
            }
        }
    }
}
fn root(save: &Path) -> Result<PathBuf> {
    let dir = suffix(save, "-backups")?;
    mkdirs(&dir)?;
    front_save_backup_exclude(cpath(&dir)?.as_ptr());
    Ok(dir)
}
fn publish(dir: &Path, side: &str, staged: Option<&Path>) -> Result<PathBuf> {
    let stamp = stamp()?;
    let mut k = 1;
    if staged.is_some() {
        for (name, index) in backups(dir, side) {
            if name.as_bytes().starts_with(stamp.as_bytes()) {
                k = k.max(index.checked_add(1).ok_or_else(|| error(EINVAL))?);
            }
        }
    }
    loop {
        let mut name = format!("{stamp} {side}");
        if k > 1 {
            name.push_str(&format!(" {k}"));
        }
        let dst = checked(dir.join(name))?;
        let result = match staged {
            Some(stage) => rename(stage, &dst, EXCL),
            None => DirBuilder::new().mode(0o755).create(&dst),
        };
        match result {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                k = k.checked_add(1).ok_or_else(|| error(EINVAL))?
            }
            Err(e) => return Err(e),
            Ok(()) => return Ok(dst),
        }
    }
}
fn start_hash(dir: &Path) -> Option<(Vec<u8>, Option<u64>)> {
    let mut line = Vec::new();
    File::open(dir.join(".hash"))
        .ok()?
        .take(127)
        .read_to_end(&mut line)
        .ok()?;
    let line = line.split(|&b| b == b'\n').next()?;
    let hash = line.get(..32)?;
    if !valid_hash(hash) {
        return None;
    }
    let count = match line.get(32) {
        None => None,
        Some(b'\t' | b' ') => std::str::from_utf8(&line[33..])
            .ok()
            .and_then(|s| s.trim_ascii_start().parse().ok()),
        _ => return None,
    };
    Some((hash.to_vec(), count))
}
fn logical_size(dir: &Path) -> Result<u64> {
    if let Some((_, Some(size))) = start_hash(dir) {
        return Ok(size);
    }
    let mut sum = 0u64;
    let mut pending: Vec<_> = FOLDERS.iter().map(|f| dir.join(f)).collect();
    while let Some(p) = pending.pop() {
        if let Some(entries) = optional(p.read_dir())? {
            for e in entries {
                let entry = e?;
                if entry.file_name() == ".DS_Store" {
                    continue;
                }
                let m = entry.metadata()?;
                if m.is_dir() {
                    pending.push(entry.path())
                } else if m.is_file() {
                    sum = sum.saturating_add(m.len());
                }
            }
        }
    }
    Ok(sum)
}
fn prune(made: &Path, side: &str, mut total: u64) {
    let Some(dir) = made.parent() else { return };
    let mut kept = 1;
    for (name, _) in backups(dir, side).into_iter().rev() {
        let p = dir.join(name);
        if p == made {
            continue;
        }
        if side == "start" && kept < KEEP {
            total = total.saturating_add(logical_size(&p).unwrap_or(0));
        }
        if kept >= KEEP || total > START_BUDGET {
            if let Err(e) = rm(&p) {
                warn!("removing old {side} backup failed ({e})");
            }
        } else {
            kept += 1;
        }
    }
}
fn staged(save: &Path, side: &str, total: u64, op: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let dir = root(save)?;
    let stage = checked(dir.join(format!(".{side}-stage.{}", unique("tmp"))))?;
    DirBuilder::new().mode(0o755).create(&stage)?;
    match op(&stage).and_then(|_| publish(&dir, side, Some(&stage))) {
        Ok(made) => {
            prune(&made, side, total);
            log!("kept {side} backup in {}", made.display());
            Ok(())
        }
        Err(e) => {
            let _ = rm(&stage);
            Err(e)
        }
    }
}
fn start_copy(save: &Path, n: usize, known: Option<&Meta>) {
    if env::var_os("DM_SAVE_BACKUPS").is_some_and(|s| s == "0") {
        return;
    }
    let result: Result<()> = (|| {
        let scanned;
        let now = match known {
            Some(m) => m,
            None => {
                scanned = scan(save, n)?;
                &scanned
            }
        };
        if now.files == 0 {
            return Ok(());
        }
        let dir = suffix(save, "-backups")?;
        if let Some((name, _)) = backups(&dir, "start").pop() {
            let last = dir.join(name);
            let same = if let Some((h, _)) = start_hash(&last) {
                h == now.hash()
            } else {
                scan(&last.join("save"), n).is_ok_and(|m| m.hash() == now.hash())
            };
            if same {
                return Ok(());
            }
        }
        staged(save, "start", now.size as u64, |stage| {
            snapshot(save, &stage.join("save"), n)?;
            let mut f = create(&stage.join(".hash"), true)?;
            f.write_all(now.hash())?;
            writeln!(f, "\t{}", now.size)?;
            finish(f)
        })
    })();
    if let Err(e) = result {
        warn!("no start copy for {} ({e})", save.display());
    }
}

// Index 0/1 refers to account/device directories and 2/3 to their
// capacity files. Old journals can omit both capacity lines.
#[derive(Clone, Copy, Default)]
struct Original {
    kind: i32,
    dev: u64,
    ino: u64,
}
impl Original {
    fn saved(self, i: usize) -> bool {
        self.kind == if i < 2 { 2 } else { 1 }
    }
    fn matches(self, p: &Path, i: usize) -> bool {
        p.symlink_metadata().is_ok_and(|m| {
            m.ino() == self.ino
                && m.dev() == self.dev
                && if i < 2 { m.is_dir() } else { m.is_file() }
        })
    }
}
fn component(i: usize) -> &'static str {
    if i < 2 { FOLDERS[i] } else { SIZES[i - 2] }
}
struct Journal {
    kept: PathBuf,
    old: [Original; 4],
}
impl Journal {
    fn read(save: &Path) -> Result<Option<Self>> {
        let Some(file) = optional(File::open(suffix(save, ".pull")?))? else {
            return Ok(None);
        };
        let mut old = [Original::default(); 4];
        let mut seen = 0;
        let mut kept = None;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let len = reader
                .by_ref()
                .take((MAX + 64) as u64)
                .read_until(b'\n', &mut line)?;
            if len == 0 {
                break;
            }
            if len >= MAX + 64 || line.contains(&0) {
                return Err(error(EINVAL));
            }
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            if let Some(v) = line.strip_prefix(b"kept\t") {
                if kept.is_some() {
                    return Err(error(EINVAL));
                }
                kept = Some(checked(PathBuf::from(OsStr::from_bytes(v)))?);
                continue;
            }
            let size = line.starts_with(b"size\t");
            if !size && !line.starts_with(b"folder\t") {
                return Err(error(EINVAL));
            }
            let mut fields = std::str::from_utf8(line)
                .map_err(|_| error(EINVAL))?
                .split_ascii_whitespace()
                .skip(1);
            let mut num = || {
                fields
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(|| error(EINVAL))
            };
            let idx = num()?;
            let kind = num()?;
            if idx > 1 || kind > if size { 1 } else { 2 } {
                return Err(error(EINVAL));
            }
            let i = idx as usize + if size { 2 } else { 0 };
            let item = Original {
                kind: kind as i32,
                dev: num()?,
                ino: num()?,
            };
            // A missing or empty original authorizes deletion during recovery.
            // Reject ambiguity before touching any component of the save.
            if seen & (1 << i) != 0
                || fields.next().is_some()
                || (!item.saved(i) && (item.dev != 0 || item.ino != 0))
            {
                return Err(error(EINVAL));
            }
            old[i] = item;
            seen |= 1 << i;
        }
        if seen == 3 {
            old[2].kind = -1;
            old[3].kind = -1;
        } else if seen != 15 {
            return Err(error(EINVAL));
        }
        Ok(Some(Self {
            kept: kept.ok_or_else(|| error(EINVAL))?,
            old,
        }))
    }
    fn write(&self, save: &Path) -> Result<()> {
        let mut body=b"# save sync (dm/host/save_sync.c): a pull of the cloud's save in progress; the next start puts this device's save back\nkept\t".to_vec();
        let name = self.kept.as_os_str().as_bytes();
        if name.contains(&b'\n') {
            return Err(error(EINVAL));
        }
        body.extend(name);
        body.push(b'\n');
        for (i, m) in self.old.iter().enumerate() {
            let kind = if i < 2 { "folder" } else { "size" };
            writeln!(body, "{kind}\t{}\t{}\t{}\t{}", i % 2, m.kind, m.dev, m.ino)?;
        }
        replace(&suffix(save, ".pull")?, &body, true)
    }
    fn put_back(&self, save: &Path, i: usize) -> Result<()> {
        let item = self.old[i];
        if item.kind < 0 {
            return Ok(());
        }
        let here = suffix(save, SUFFIXES[i])?;
        let remove = |p: &Path| {
            if i < 2 {
                rm(p)
            } else {
                optional(fs::remove_file(p)).map(|_| ())
            }
        };
        if !item.saved(i) {
            remove(&here)?;
            if i < 2 && item.kind == 1 {
                mkdirs(&here)?;
            }
            return Ok(());
        }
        if self.kept.as_os_str().is_empty() {
            return if item.matches(&here, i) {
                Ok(())
            } else {
                Err(error(EIO))
            };
        }
        let old = checked(self.kept.join(component(i)))?;
        if item.matches(&here, i) {
            return remove(&old);
        }
        if !item.matches(&old, i) {
            return Err(error(EIO));
        }
        if here.try_exists()? {
            rename(&old, &here, SWAP)?;
            remove(&old)
        } else {
            fs::rename(old, here)
        }
    }
    fn recover(&self, save: &Path, n: usize) -> Result<()> {
        let mut result = Ok(());
        for i in components(n) {
            if let Err(e) = self.put_back(save, i) {
                result = Err(e);
            }
        }
        result?;
        if !self.kept.as_os_str().is_empty() {
            let _ = fs::remove_dir(&self.kept);
        }
        optional(fs::remove_file(suffix(save, ".pull")?))?;
        Ok(())
    }
    fn capture(save: &Path, n: usize) -> Result<Self> {
        let mut old = [Original::default(); 4];
        let mut need = false;
        for i in components(n) {
            let here = suffix(save, SUFFIXES[i])?;
            let Some(m) = optional(here.symlink_metadata())? else {
                continue;
            };
            if i < 2 && m.is_dir() && !has_entries(&here)? {
                old[i].kind = 1;
                continue;
            }
            if !(if i < 2 { m.is_dir() } else { m.is_file() }) {
                return Err(error(EINVAL));
            }
            old[i] = Original {
                kind: if i < 2 { 2 } else { 1 },
                dev: m.dev(),
                ino: m.ino(),
            };
            need = true;
        }
        let kept = if need {
            publish(&root(save)?, "local", None)?
        } else {
            PathBuf::new()
        };
        Ok(Self { kept, old })
    }
    fn install(&self, save: &Path, n: usize, from: &Path) -> Result<()> {
        for i in components(n) {
            let here = suffix(save, SUFFIXES[i])?;
            let incoming = checked(from.join(component(i)))?;
            if self.old[i].saved(i) {
                let old = checked(self.kept.join(component(i)))?;
                if incoming.try_exists()? {
                    fs::rename(incoming, &old)?;
                    rename(&old, &here, SWAP)?;
                } else {
                    fs::rename(here, old)?;
                }
            } else if incoming.try_exists()? {
                if i < 2 && here.try_exists()? {
                    rename(&incoming, &here, SWAP)?;
                } else {
                    fs::rename(incoming, here)?;
                }
            }
        }
        // Journal removal commits the pull. Staging has never held the
        // user's only copy, so cleanup is safe even if rollback fails.
        fs::remove_file(suffix(save, ".pull")?)
    }
}
fn pull(target: &Target, bundle: &Path, stage: &Path) -> Result<bool> {
    let save = &target.save;
    let n = target.folders();
    let r: Result<()> = (|| {
        mkdirs(stage)?;
        let meta = verify(bundle, Some(stage)).map_err(ReadFailure::error)?;
        if n == 1
            && meta.files > 0
            && !stage.join("save").try_exists()?
            && !stage.join("save.size").try_exists()?
        {
            return Err(error(EINVAL));
        }
        let journal = Journal::capture(save, n)?;
        if let Err(e) = journal.write(save) {
            if !journal.kept.as_os_str().is_empty() {
                let _ = fs::remove_dir(journal.kept);
            }
            return Err(e);
        }
        if let Err(e) = journal.install(save, n, stage) {
            journal.recover(save, n)?;
            return Err(e);
        }
        if !journal.kept.as_os_str().is_empty() {
            prune(&journal.kept, "local", 0);
        }
        target.record(meta.hash());
        Ok(())
    })();
    if let Err(e) = r {
        warn!("bringing in cloud save failed ({e})");
        if Journal::read(save)?.is_some() {
            return Err(e);
        }
        return Ok(false);
    }
    Ok(true)
}

// Cloud coordination on Mac calls these POSIX operations under
// NSFileCoordinator. Keep the file identity from fstat on the open source.
fn identity(m: &Metadata) -> CloudId {
    let mut id = CloudId::default();
    id.present = 1;
    id.dev = m.dev();
    id.ino = m.ino();
    id.size = m.len() as i64;
    id.mtime_sec = m.mtime();
    id.mtime_nsec = m.mtime_nsec();
    id
}
fn same_file(m: &Metadata, old: &CloudId) -> bool {
    m.is_file()
        && m.dev() == old.dev
        && m.ino() == old.ino
        && m.len() as i64 == old.size
        && m.mtime() == old.mtime_sec
        && m.mtime_nsec() == old.mtime_nsec
}
fn placeholder(cloud: &Path) -> bool {
    let Some(file) = cloud.file_name() else {
        return false;
    };
    let mut name = OsString::from(".");
    name.push(file);
    name.push(".icloud");
    cloud.with_file_name(name).symlink_metadata().is_ok()
}
fn fetch_copy(cloud: &Path, local: &Path, id: Option<&mut CloudId>) -> Result<i32> {
    let Some(mut src) = optional(File::open(cloud))? else {
        return if placeholder(cloud) {
            Err(error(EAGAIN))
        } else {
            Ok(0)
        };
    };
    let before = if id.is_some() {
        let m = src.metadata()?;
        if !m.is_file() {
            return Err(error(EINVAL));
        }
        Some(identity(&m))
    } else {
        None
    };
    let mut out = create(local, false)?;
    let r = (|| {
        io::copy(&mut src, &mut out)?;
        if let (Some(expected), Some(id)) = (before, id) {
            if !src.metadata().is_ok_and(|m| same_file(&m, &expected)) {
                return Err(error(EAGAIN));
            }
            finish(out)?;
            *id = expected;
        } else {
            finish(out)?;
        }
        Ok(1)
    })();
    if r.is_err() {
        let _ = fs::remove_file(local);
    }
    r
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_fetch_copy(cloud: Text, local: Text, id: *mut CloudId) -> i32 {
    if !id.is_null() {
        unsafe {
            id.write(CloudId::default());
        }
    }
    let id = unsafe { id.as_mut() };
    unsafe { path(cloud).and_then(|p| fetch_copy(p, path(local)?, id)) }.unwrap_or_else(failed)
}
fn lock_fd(fd: i32, op: i32) -> Result<()> {
    loop {
        match unsafe { check(flock(fd, op)) } {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}
struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn store_conditional(local: &Path, cloud: &Path, expected: &CloudId) -> Result<i32> {
    let dir = cloud
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    mkdirs(dir)?;
    let name = suffix(cloud, &format!(".{}", unique("nosync")))?;
    let mut input = File::open(local)?;
    let mut out = create(&name, true)?;
    let part = TempFile(name);
    io::copy(&mut input, &mut out)?;
    sync(&out)?;
    finish(out)?;
    let directory = File::open(dir)?;
    lock_fd(directory.as_raw_fd(), LOCK_EX)?;
    let r = (|| {
        if expected.present == 0 {
            if placeholder(cloud) {
                return Ok(0);
            }
            match rename(&part.0, cloud, EXCL) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(0),
                r => r.map(|_| 1),
            }
        } else {
            if !optional(cloud.symlink_metadata())?.is_some_and(|m| same_file(&m, expected)) {
                return Ok(0);
            }
            fs::rename(&part.0, cloud)?;
            Ok(1)
        }
    })();
    let _ = lock_fd(directory.as_raw_fd(), LOCK_UN);
    r
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ss_store_conditional(
    local: Text,
    cloud: Text,
    expected: *const CloudId,
) -> i32 {
    let Some(expected) = (unsafe { expected.as_ref() }) else {
        return failed(error(EINVAL));
    };
    unsafe { path(cloud).and_then(|p| store_conditional(path(local)?, p, expected)) }
        .unwrap_or_else(failed)
}

// A timeout drops the receiving end. The worker owns a unique part file
// until the result is received. A late answer can never replace a new one.
fn fetch(cloud: &Path, local: &Path, wait: Duration, observe: bool) -> Result<(bool, CloudId)> {
    let cloud = cpath(cloud)?;
    let name = suffix(local, &format!(".{}", unique("part")))?;
    let file = cpath(&name)?;
    let (tx, rx) = mpsc::channel();
    Builder::new().name("save-fetch".into()).spawn(move || {
        let part = TempFile(name);
        let mut id = CloudId::default();
        let status = unsafe {
            front_save_sync_fetch(
                cloud.as_ptr(),
                file.as_ptr(),
                if observe { &mut id } else { ptr::null_mut() },
            )
        };
        let _ = tx.send((check(status).map(|_| status == 1), id, part));
    })?;
    let (found, id, part) = rx.recv_timeout(wait).map_err(|_| error(60))?;
    let found = found?;
    if found {
        fs::rename(&part.0, local)?;
    }
    Ok((found, id))
}

struct Remote {
    status: i32,
    damaged: bool,
    meta: Meta,
}
impl Remote {
    fn read(target: &Target, local: &Path, timeout: Duration) -> Self {
        let mut r = Self {
            status: -1,
            damaged: false,
            meta: Meta::empty(),
        };
        match fetch(&target.cloud, local, timeout, false) {
            Err(e) => {
                log!("cloud save unavailable ({e})");
            }
            Ok((false, _)) => r.status = 0,
            Ok((true, _)) => match verify(local, None) {
                Ok(m) => {
                    r.meta = m;
                    r.status = 1;
                }
                Err(ReadFailure::Malformed) => {
                    warn!("damaged cloud save");
                    r.damaged = true;
                    r.status = 0;
                }
                Err(ReadFailure::Unavailable(e)) => {
                    warn!("cannot verify cloud save ({e})");
                }
            },
        }
        r
    }
    fn same_title(&self, t: &Target) -> bool {
        self.status != 1 || bytes(&self.meta.title).eq_ignore_ascii_case(&t.title)
    }
    fn compare(&self, local: &Meta, base: &[u8], ask: bool) -> (Way, bool) {
        decide(
            local.hash(),
            if self.damaged { b"" } else { base },
            self.meta.hash(),
            local.saved,
            self.meta.saved,
            ask,
        )
    }
}
impl Target {
    fn send(&self) -> bool {
        let r = (|| {
            let tmp = suffix(&self.save, ".sync-tmp")?;
            let dir = tmp.join("out");
            rm(&dir)?;
            mkdirs(&dir)?;
            let result = self.upload(&dir);
            let _ = rm(&dir);
            let _ = fs::remove_dir(tmp);
            result
        })();
        match r {
            Ok(ok) => ok,
            Err(e) => {
                warn!("sending {} failed ({e})", self.save.display());
                false
            }
        }
    }
    fn upload(&self, tmp: &Path) -> Result<bool> {
        let snap = checked(tmp.join("s"))?;
        let packed = checked(tmp.join("save.dmsync"))?;
        let theirs = checked(tmp.join("cloud.dmsync"))?;
        unsafe {
            check(dm_fs_snapshot_committed(
                cpath(&self.save)?.as_ptr(),
                cpath(&snap)?.as_ptr(),
            ))?;
        }
        let mine = archive(&snap, self.folders(), &self.title, &packed)?;
        let base = self.base();
        if mine.files == 0 || mine.hash() == base {
            return Ok(true);
        }
        let (found, id) = fetch(&self.cloud, &theirs, FETCH, true)?;
        let mut damaged = None;
        if !found && !base.is_empty() {
            log!("deferred send, previously synced save is missing");
            return Ok(false);
        }
        if found {
            match verify(&theirs, None) {
                Err(ReadFailure::Unavailable(e)) => return Err(e),
                Err(ReadFailure::Malformed) => {
                    let dir = publish(&root(&self.save)?, "cloud", None)?;
                    let dest = checked(dir.join("save.dmsync"))?;
                    if let Err(e) = fs::rename(&theirs, &dest) {
                        let _ = fs::remove_dir(dir);
                        return Err(e);
                    }
                    damaged = Some((dir, dest));
                }
                Ok(other) => {
                    if !bytes(&other.title).eq_ignore_ascii_case(&self.title) {
                        warn!("cloud save is for a different title");
                        return Ok(false);
                    }
                    if other.hash() == mine.hash() {
                        self.record(mine.hash());
                        return Ok(true);
                    }
                    if other.files > 0 && other.hash() != base {
                        log!("cloud save changed, deferring until next start");
                        return Ok(false);
                    }
                }
            }
        }
        let upload: Result<bool> = (|| {
            mkdirs(self.cloud.parent().ok_or_else(|| error(EINVAL))?)?;
            let status = unsafe {
                front_save_sync_store(cpath(&packed)?.as_ptr(), cpath(&self.cloud)?.as_ptr(), &id)
            };
            check(status)?;
            Ok(status == 1)
        })();
        if let Some((dir, dest)) = damaged {
            if matches!(upload, Ok(true)) {
                prune(&dir, "cloud", 0);
                warn!("kept damaged cloud save in {}", dir.display());
            } else {
                let _ = fs::remove_file(dest);
                let _ = fs::remove_dir(dir);
            }
        }
        if !upload? {
            log!("deferred send after concurrent replacement");
            return Ok(false);
        }
        self.record(mine.hash());
        log!("sent {} files to {}", mine.files, self.cloud.display());
        Ok(true)
    }
}

// Process ownership follows the lock inode, including aliases. The atfork
// handlers hold the same mutex as insertion and release. In a child, close
// descriptors without flock(LOCK_UN), which would unlock the parent's copy.
struct StoreLock {
    dev: u64,
    ino: u64,
    id: u64,
    persistent: bool,
    temporary: usize,
    fd: i32,
}
struct Table {
    mutex: UnsafeCell<[u64; 8]>,
    locks: UnsafeCell<Vec<StoreLock>>,
}
// SAFETY: all accesses to locks are guarded by the pthread mutex, including
// the fork callbacks. No references into the table escape the critical section.
unsafe impl Sync for Table {}
static TABLE: Table = Table {
    mutex: UnsafeCell::new([0x32aaaba7, 0, 0, 0, 0, 0, 0, 0]),
    locks: UnsafeCell::new(Vec::new()),
};
extern "C" fn before_fork() {
    unsafe {
        pthread_mutex_lock(TABLE.mutex.get().cast());
    }
}
extern "C" fn after_fork() {
    unsafe {
        pthread_mutex_unlock(TABLE.mutex.get().cast());
    }
}
extern "C" fn child() {
    unsafe {
        let locks = &mut *TABLE.locks.get();
        for entry in locks.iter() {
            close(entry.fd);
        }
        locks.clear();
    }
    after_fork();
}
fn table<T>(f: impl FnOnce(&mut Vec<StoreLock>) -> T) -> T {
    before_fork();
    let r = f(unsafe { &mut *TABLE.locks.get() });
    after_fork();
    r
}
fn acquire(save: &Path, persistent: bool) -> Result<u64> {
    static INIT: Once = Once::new();
    static ID: AtomicU64 = AtomicU64::new(1);
    INIT.call_once(|| unsafe {
        pthread_atfork(before_fork, after_fork, child);
    });
    let lock = suffix(trimmed(save), ".lock")?;
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .custom_flags(NOFOLLOW)
        .open(lock)?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(error(EINVAL));
    }
    table(|locks| {
        if let Some(entry) = locks
            .iter_mut()
            .find(|e| e.dev == m.dev() && e.ino == m.ino())
        {
            if persistent {
                entry.persistent = true;
            } else {
                entry.temporary += 1;
            }
            return Ok(entry.id);
        }
        locks.try_reserve(1).map_err(|_| error(12))?;
        lock_fd(f.as_raw_fd(), LOCK_EX | LOCK_NB)?;
        let id = ID.fetch_add(1, Ordering::Relaxed);
        locks.push(StoreLock {
            dev: m.dev(),
            ino: m.ino(),
            id,
            persistent,
            temporary: usize::from(!persistent),
            fd: f.into_raw_fd(),
        });
        Ok(id)
    })
}
fn lock_error(e: Error) -> i32 {
    let busy = e.kind() == ErrorKind::WouldBlock;
    let result = failed(e);
    if busy { 1 } else { result }
}
impl StoreLock {
    fn release(self) {
        let _ = lock_fd(self.fd, LOCK_UN);
        unsafe {
            close(self.fd);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn save_store_acquire(base: Text) -> i32 {
    unsafe { path(base) }
        .and_then(|save| acquire(save, true))
        .map_or_else(lock_error, |_| 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn save_store_acquire_temp(base: Text, out: *mut u64) -> i32 {
    if out.is_null() {
        return failed(error(EINVAL));
    }
    unsafe {
        out.write(0);
    }
    unsafe { path(base) }
        .and_then(|save| acquire(save, false))
        .map_or_else(lock_error, |id| {
            unsafe {
                out.write(id);
            }
            0
        })
}
#[unsafe(no_mangle)]
extern "C" fn save_store_release(token: u64) {
    if token == 0 {
        return;
    }
    table(|locks| {
        if let Some(index) = locks.iter().position(|e| e.id == token) {
            let e = &mut locks[index];
            e.temporary = e.temporary.saturating_sub(1);
            if !e.persistent && e.temporary == 0 {
                locks.swap_remove(index).release();
            }
        }
    });
}
#[unsafe(no_mangle)]
extern "C" fn save_store_release_all() {
    table(|locks| {
        for entry in locks.drain(..) {
            entry.release();
        }
    });
}

// A single sender services all eight users. The game only updates a commit
// counter and signals the condition variable. No save lock or cloud operation
// runs while holding the sender mutex.
#[derive(Default)]
struct Slot {
    target: Option<Target>,
    offline: bool,
    want: bool,
    busy: bool,
    failed: bool,
    commits: u64,
    sent: u64,
    quiet: Option<Instant>,
}
impl Slot {
    fn pending(&self) -> bool {
        self.want || self.busy || self.commits != self.sent
    }
}
#[derive(Default)]
struct State {
    slots: [Slot; USERS],
    worker: Option<JoinHandle<()>>,
    stop: bool,
}
static STATE: std::sync::LazyLock<Mutex<State>> =
    std::sync::LazyLock::new(|| Mutex::new(State::default()));
static WAKE: Condvar = Condvar::new();
static CHOICE_USED: AtomicBool = AtomicBool::new(false);
static MOUNT: [Mutex<Option<i32>>; USERS] = [const { Mutex::new(None) }; USERS];
static ACTIVE: [AtomicBool; USERS] = [const { AtomicBool::new(false) }; USERS];
static TRANSFER: [Mutex<()>; USERS] = [const { Mutex::new(()) }; USERS];
fn sender() {
    let mut next = 0;
    let mut state = STATE.lock().unwrap();
    loop {
        let order = (0..USERS).map(|k| (next + k) % USERS);
        let now = Instant::now();
        let chosen = order.clone().find(|&i| state.slots[i].want).or_else(|| {
            order.clone().find(|&i| {
                let slot = &state.slots[i];
                slot.commits != slot.sent && slot.quiet.is_some_and(|end| end <= now)
            })
        });
        let Some(user) = chosen else {
            if state.stop {
                return;
            }
            let until = state
                .slots
                .iter()
                .filter(|s| s.commits != s.sent)
                .filter_map(|s| s.quiet)
                .min();
            state = match until {
                Some(end) => {
                    WAKE.wait_timeout(state, end.saturating_duration_since(now))
                        .unwrap()
                        .0
                }
                None => WAKE.wait(state).unwrap(),
            };
            continue;
        };
        next = (user + 1) % USERS;
        let slot = &mut state.slots[user];
        let upto = slot.commits;
        let target = slot.target.clone().unwrap();
        slot.want = false;
        slot.busy = true;
        drop(state);
        let ok = {
            let _guard = TRANSFER[user].lock().unwrap();
            target.send()
        };
        state = STATE.lock().unwrap();
        let slot = &mut state.slots[user];
        slot.busy = false;
        slot.failed = !ok;
        slot.sent = upto;
        WAKE.notify_all();
    }
}
fn activate(target: Target, want: bool, failed: bool) {
    let user = target.user;
    let mut state = STATE.lock().unwrap();
    if state.worker.is_none() {
        match Builder::new().name("save-sync".into()).spawn(sender) {
            Ok(th) => state.worker = Some(th),
            Err(e) => {
                warn!("sender unavailable ({e})");
                return;
            }
        }
    }
    state.slots[user] = Slot {
        target: Some(target),
        want,
        failed,
        ..Slot::default()
    };
    ACTIVE[user].store(true, Ordering::Release);
    WAKE.notify_all();
}

fn mount_once(save: &Path, title: &[u8], user: usize, allow: bool) -> Result<()> {
    let _guard = TRANSFER[user].lock().unwrap();
    let n = folders(user);
    if let Some(journal) = Journal::read(save)? {
        log!("restoring interrupted pull");
        journal.recover(save, n)?;
    }
    clean_stages(save);
    let Some(cloud) = cloud_path(None, title, user) else {
        start_copy(save, n, None);
        return Ok(());
    };
    let choice = choice(allow);
    if choice == Choice::Offline {
        log!("offline, uploads disabled");
        start_copy(save, n, None);
        STATE.lock().unwrap().slots[user].offline = true;
        return Ok(());
    }
    if matches!(choice, Choice::Select(..)) {
        CHOICE_USED.store(true, Ordering::Release);
    }
    let target = Target {
        save: save.to_path_buf(),
        cloud,
        title: title.to_owned(),
        user,
    };
    let tmp = match suffix(save, ".sync-tmp").and_then(|p| {
        rm(&p)?;
        mkdirs(&p)?;
        Ok(p)
    }) {
        Ok(p) => p,
        Err(e) => {
            warn!("cannot stage cloud fetch ({e})");
            start_copy(save, n, None);
            return Ok(());
        }
    };
    let mine = match scan(save, n) {
        Ok(m) => m,
        Err(e) => {
            warn!("local save unreadable ({e})");
            let _ = rm(&tmp);
            return Ok(());
        }
    };
    let base = target.base();
    let theirs = tmp.join("in.dmsync");
    let remote = Remote::read(&target, &theirs, FETCH);
    let mut failed = remote.status < 0 || !remote.same_title(&target);
    let mut way = if failed {
        Way::Keep
    } else {
        remote.compare(&mine, &base, choice != Choice::Auto).0
    };
    if way == Way::Ask
        && let Choice::Select(pick, hash) = choice
    {
        if hash == remote.meta.hash() {
            way = pick;
        } else {
            warn!("cloud save changed since the player chose");
        }
    }
    let mut pulled = false;
    let mut want = false;
    match way {
        Way::Pull => {
            let result = pull(&target, &theirs, &tmp.join("in"));
            if result.is_err() {
                let _ = rm(&tmp);
            }
            pulled = result?;
            failed = !pulled;
            if pulled {
                log!(
                    "brought in cloud save from {}",
                    String::from_utf8_lossy(remote.meta.model())
                );
            }
        }
        Way::Push => {
            if remote.meta.files > 0 && remote.meta.hash() != base {
                let backup = staged(save, "cloud", 0, |stage| {
                    verify(&theirs, Some(stage))
                        .map(|_| ())
                        .map_err(ReadFailure::error)
                });
                match backup {
                    Ok(()) => target.record(remote.meta.hash()),
                    Err(e) => {
                        warn!("cannot back up cloud save ({e}), deferring upload");
                        failed = true;
                    }
                }
            } else if remote.meta.files == 0 && !base.is_empty() {
                target.record(b"");
            }
            want = !failed;
        }
        Way::Ask => {
            log!("save conflict, waiting for the player to choose on next start");
            failed = true;
        }
        Way::Keep => {
            if !failed && remote.status > 0 && mine.files > 0 {
                target.record(mine.hash());
            }
        }
    }
    let _ = rm(&tmp);
    start_copy(save, n, Some(if pulled { &remote.meta } else { &mine }));
    activate(target, want, failed);
    Ok(())
}
#[unsafe(no_mangle)]
extern "C" fn save_sync_choice_used() -> i32 {
    CHOICE_USED.load(Ordering::Acquire).into()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn save_sync_mount_user(
    save: Text,
    title: Text,
    user: i32,
    allow_choice: i32,
) -> i32 {
    let user = user as usize;
    let Some(mutex) = MOUNT.get(user) else {
        return failed(error(EINVAL));
    };
    let mut mounted = mutex.lock().unwrap();
    if let Some(r) = *mounted {
        return r;
    }
    let save = match unsafe { path(save) } {
        Ok(s) => trimmed(s),
        Err(e) => return failed(e),
    };
    if let Err(e) = acquire(save, true) {
        warn!("cannot lock save store ({e})");
        return lock_error(e);
    }
    let result = mount_once(save, unsafe { text(title) }, user, allow_choice != 0);
    if let Err(e) = &result {
        warn!("recovery incomplete, save not mounted ({e})");
    }
    let r = done(result);
    *mounted = Some(r);
    r
}
#[unsafe(no_mangle)]
unsafe extern "C" fn save_sync_mount(save: Text, title: Text) -> i32 {
    unsafe { save_sync_mount_user(save, title, 0, 1) }
}
#[unsafe(no_mangle)]
extern "C" fn save_sync_committed_user(user: i32) {
    let user = user as usize;
    if !ACTIVE.get(user).is_some_and(|a| a.load(Ordering::Acquire)) {
        return;
    }
    let mut state = STATE.lock().unwrap();
    let slot = &mut state.slots[user];
    if slot.target.is_none() {
        return;
    }
    slot.commits = slot.commits.wrapping_add(1);
    slot.quiet = Some(Instant::now() + QUIET);
    WAKE.notify_all();
}
#[unsafe(no_mangle)]
extern "C" fn save_sync_committed() {
    save_sync_committed_user(0)
}
#[unsafe(no_mangle)]
extern "C" fn save_sync_flush(timeout_ms: i32) -> i32 {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
    let mut state = STATE.lock().unwrap();
    for slot in &mut state.slots {
        if slot.target.is_some() && (slot.commits != slot.sent || slot.failed || slot.busy) {
            slot.want = true;
        }
    }
    WAKE.notify_all();
    while state.slots.iter().any(Slot::pending) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return 0;
        }
        state = WAKE.wait_timeout(state, left).unwrap().0;
    }
    i32::from(state.slots.iter().all(|s| !s.offline && !s.failed))
}
#[unsafe(no_mangle)]
extern "C" fn dm_save_sync_stop() {
    let mut guards = MOUNT.each_ref().map(|m| m.lock().unwrap());
    for guard in &mut guards {
        **guard = None;
    }
    save_sync_flush(500);
    let th = {
        let mut state = STATE.lock().unwrap();
        state.stop = true;
        WAKE.notify_all();
        state.worker.take()
    };
    if let Some(th) = th {
        let _ = th.join();
    }
    let mut state = STATE.lock().unwrap();
    for active in &ACTIVE {
        active.store(false, Ordering::Release);
    }
    *state = State::default();
    CHOICE_USED.store(false, Ordering::Release);
    WAKE.notify_all();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn save_sync_after_exit_user(save: Text, title: Text, user: i32) -> i32 {
    let user = user as usize;
    let Ok(p) = (unsafe { path(save) }) else {
        return 1;
    };
    if user >= USERS {
        return 1;
    }
    let save = trimmed(p);
    let title = unsafe { text(title) };
    let _guard = TRANSFER[user].lock().unwrap();
    let Ok(token) = acquire(save, false) else {
        return 0;
    };
    let ok = if !matches!(Journal::read(save), Ok(None)) {
        false
    } else if let Some(cloud) = cloud_path(None, title, user) {
        choice(true) != Choice::Offline
            && Target {
                save: save.to_owned(),
                cloud,
                title: title.to_vec(),
                user,
            }
            .send()
    } else {
        true
    };
    save_store_release(token);
    ok.into()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn save_sync_after_exit(save: Text, title: Text) -> i32 {
    unsafe { save_sync_after_exit_user(save, title, 0) }
}
fn report(
    save: &Path,
    title: &[u8],
    folder: Option<&Path>,
    user: usize,
    wait: i32,
) -> Result<Vec<u8>> {
    let save = trimmed(save);
    let mine = scan(save, folders(user))?;
    let mut remote = Remote {
        status: 0,
        meta: Meta::empty(),
        damaged: false,
    };
    let mut conflict = false;
    let mut same = true;
    let cloud = cloud_path(folder, title, user);
    let on = cloud.is_some();
    if let Some(cloud) = cloud {
        let target = Target {
            save: save.to_owned(),
            title: title.to_owned(),
            cloud,
            user,
        };
        let base = target.base();
        remote.status = -1;
        if let Ok(tmp) = suffix(save, ".sync-tmp")
            && mkdirs(&tmp).is_ok()
        {
            let local = tmp.join(format!("report-{}", unique("dmsync")));
            let timeout = if wait <= 0 {
                FETCH
            } else {
                Duration::from_millis(wait as u64)
            };
            remote = Remote::read(&target, &local, timeout);
            let _ = fs::remove_file(local);
            let _ = fs::remove_dir(tmp);
        }
        same = remote.same_title(&target);
        if remote.status >= 0 && same {
            conflict = remote.compare(&mine, &base, true).1;
        }
    }
    let pending = !matches!(Journal::read(save), Ok(None));
    let other = &remote.meta;
    fn display_hash(m: &Meta) -> String {
        if m.hash().is_empty() {
            "-".into()
        } else {
            String::from_utf8_lossy(m.hash()).into_owned()
        }
    }
    let mut buf=format!("sync={} cloud={} local={} saved={} files={} size={} chash={} csaved={} cfiles={} csize={} cdevice=",
        on as i32,remote.status,display_hash(&mine),mine.saved,mine.files,mine.size,display_hash(other),other.saved,other.files,other.size).into_bytes();
    if other.model().is_empty() {
        buf.push(b'-');
    } else {
        buf.extend(
            other
                .model()
                .iter()
                .map(|b| if matches!(b, b' ' | b'=') { b'_' } else { *b }),
        );
    }
    write!(
        buf,
        " sametitle={} conflict={} pull={}",
        same as i32,
        (conflict && !pending) as i32,
        pending as i32
    )?;
    Ok(buf)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn save_sync_report_user(
    save: Text,
    title: Text,
    folder: Text,
    user: i32,
    wait: i32,
    out: *mut c_char,
    n: usize,
) -> i32 {
    let user = user as usize;
    let title = unsafe { text(title) };
    if out.is_null() || n == 0 || user >= USERS || title.is_empty() {
        return -1;
    }
    let Ok(p) = (unsafe { path(save) }) else {
        return -1;
    };
    let dir = if folder.is_null() {
        None
    } else {
        Some(Path::new(OsStr::from_bytes(unsafe { text(folder) })))
    };
    match report(p, title, dir, user, wait) {
        Err(e) => failed(e),
        Ok(line) => {
            let len = line.len().min(n - 1);
            unsafe {
                ptr::copy_nonoverlapping(line.as_ptr(), out.cast(), len);
                out.add(len).write(0);
            }
            if len == line.len() { 0 } else { -1 }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn save_sync_report(
    save: Text,
    title: Text,
    folder: Text,
    wait: i32,
    out: *mut c_char,
    n: usize,
) -> i32 {
    unsafe { save_sync_report_user(save, title, folder, 0, wait, out, n) }
}
