//! Reclaim only previous runs' Metal compiler state. An unbundled executable
//! shares its Metal cache with unrelated apps and must never own that cache.
//! The host keeps the returned shared lock descriptor until process exit.
use crate::metal_library::{Id, objc_getClass, objc_msgSend, sel_registerName, send, string};
use core::ffi::{CStr, c_char, c_int};
use core::ptr::null_mut;
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::path::{Path, PathBuf};

// Darwin arm64 <sys/fcntl.h>, <sys/file.h> and <sys/dirent.h>.
const NOFOLLOW: i32 = 0x100;
const DIRECTORY: i32 = 0x100000;
const CLOEXEC: i32 = 0x1000000;
const REMOVEDIR: i32 = 0x80;
const SHARED: i32 = 1;
const EXCLUSIVE_NONBLOCK: i32 = 2 | 4;
const PREFIX: &[u8] = b"gpuarchiver-";
#[repr(C)]
struct Dirent {
    ino: u64,
    seekoff: u64,
    reclen: u16,
    namlen: u16,
    kind: u8,
    name: [c_char; 0],
}
const _: () = assert!(core::mem::offset_of!(Dirent, name) == 21);
unsafe extern "C" {
    fn dlsym(handle: Id, name: *const c_char) -> Id;
    fn confstr(key: c_int, dest: *mut c_char, capacity: usize) -> usize;
    fn openat(fd: c_int, name: *const c_char, flags: c_int, ...) -> c_int;
    fn unlinkat(fd: c_int, name: *const c_char, flags: c_int) -> c_int;
    fn flock(fd: c_int, op: c_int) -> c_int;
    fn fdopendir(fd: c_int) -> Id;
    fn closedir(dir: Id) -> c_int;
    fn readdir(dir: Id) -> *const Dirent;
    fn __error() -> *mut c_int;
}

unsafe fn path(value: Id) -> Option<PathBuf> {
    unsafe {
        let raw = send!(value, c"fileSystemRepresentation"; *const c_char);
        if raw.is_null() {
            return None;
        }
        let p = PathBuf::from(OsStr::from_bytes(CStr::from_ptr(raw).to_bytes()));
        p.is_absolute().then_some(p)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_gpuarchiver_app_dir() -> Id {
    // NSBundle and all returned paths are +0 objects, retained by the host
    // while the cleanup block is enqueued. No process-global NSString needed.
    unsafe {
        let app = send!(objc_getClass(c"NSBundle".as_ptr()), c"mainBundle"; Id);
        let bundle = send!(app, c"bundleIdentifier"; Id);
        let name = send!(bundle, c"UTF8String"; *const c_char);
        if name.is_null() {
            return null_mut();
        }
        let id = CStr::from_ptr(name).to_bytes();
        if id.is_empty() || matches!(id, b"." | b"..") || id.contains(&b'/') {
            return null_mut();
        }
        let metal = dlsym((-2isize) as Id, c"MTLGetGPUArchiverCachePath".as_ptr());
        if !metal.is_null() {
            let get: unsafe extern "C" fn() -> Id = core::mem::transmute(metal);
            let folder = get();
            if send!(folder, c"isKindOfClass:", Id => objc_getClass(c"NSString".as_ptr()); bool)
                && send!(folder, c"length"; usize) > 0
            {
                let folder = send!(folder, c"stringByStandardizingPath"; Id);
                // An unexpected shared or foreign path must disable cleanup.
                let suffix = Path::new(OsStr::from_bytes(id)).join("com.apple.gpuarchiver");
                return if path(folder).is_some_and(|p| p.ends_with(suffix)) {
                    folder
                } else {
                    null_mut()
                };
            }
        }
        let mut buf = [0i8; 1024];
        let n = confstr(65538, buf.as_mut_ptr(), buf.len()); // _CS_DARWIN_USER_CACHE_DIR
        let base = if (2..=buf.len()).contains(&n) {
            string(CStr::from_ptr(buf.as_ptr()))
        } else {
            let files = send!(objc_getClass(c"NSFileManager".as_ptr()), c"defaultManager"; Id);
            let dirs = send!(files, c"URLsForDirectory:inDomains:", usize => 13, usize => 1; Id);
            let url = send!(dirs, c"firstObject"; Id);
            send!(url, c"path"; Id)
        };
        let base = send!(base, c"stringByAppendingPathComponent:", Id => bundle; Id);
        let dir = send!(base, c"stringByAppendingPathComponent:", Id => string(c"com.apple.gpuarchiver"); Id);
        send!(dir, c"stringByStandardizingPath"; Id)
    }
}

fn root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY | NOFOLLOW)
        .open(path)
}

fn child(parent: &File, name: &CStr) -> io::Result<File> {
    // SAFETY: single component, no symlink chasing. Only adopt an owned fd.
    let fd = unsafe {
        openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            DIRECTORY | NOFOLLOW | CLOEXEC,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

struct Stream(Id);
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            closedir(self.0);
        }
    }
}

fn names(dir: &File) -> io::Result<Vec<CString>> {
    let copy = child(dir, c".")?;
    // SAFETY: fdopendir consumes its fd only on success. Copy each name out
    // before the following readdir invalidates the current variable-size entry.
    unsafe {
        let raw = fdopendir(copy.as_raw_fd());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _ = copy.into_raw_fd();
        let stream = Stream(raw);
        let mut names = Vec::new();
        loop {
            *__error() = 0;
            let p = readdir(stream.0);
            if p.is_null() {
                if *__error() != 0 {
                    return Err(io::Error::last_os_error());
                }
                break;
            }
            let n = (*p).namlen as usize;
            if n == 0 || n + 21 >= (*p).reclen as usize {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let bytes = core::slice::from_raw_parts(p.cast::<u8>().add(21), n);
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            if bytes.contains(&b'/') {
                return Err(io::ErrorKind::InvalidData.into());
            }
            names.push(CString::new(bytes)?);
        }
        Ok(names)
    }
}

fn identity(file: &File) -> io::Result<[u8; 16]> {
    let m = file.metadata()?;
    let mut id = [0; 16];
    id[..8].copy_from_slice(&m.dev().to_ne_bytes());
    id[8..].copy_from_slice(&m.ino().to_ne_bytes());
    Ok(id)
}

// Each opaque array member is immutable NSData owning (device,inode,name).
// Only NSArray.count and passing the snapshot back are part of the host ABI.
unsafe fn snapshot(dir: &File) -> io::Result<Id> {
    let out = unsafe { send!(objc_getClass(c"NSMutableArray".as_ptr()), c"array"; Id) };
    for name in names(dir)? {
        if !name.to_bytes().starts_with(PREFIX) {
            continue;
        }
        let Ok(folder) = child(dir, &name) else {
            continue;
        };
        let mut bytes = identity(&folder)?.to_vec();
        bytes.extend_from_slice(name.to_bytes());
        unsafe {
            let record = send!(objc_getClass(c"NSData".as_ptr()), c"dataWithBytes:length:", *const u8 => bytes.as_ptr(), usize => bytes.len(); Id);
            if !record.is_null() {
                send!(out, c"addObject:", Id => record; ());
            }
        }
    }
    Ok(out)
}

fn claim(dir: &Path) -> io::Result<(File, Id)> {
    fs::create_dir_all(dir)?;
    let folder = root(dir)?;
    let parent = dir.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .custom_flags(NOFOLLOW)
        .open(parent.join("gpuarchiver.lock"))?;
    if !lock.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let fd = lock.as_raw_fd();
    let old = if unsafe { flock(fd, EXCLUSIVE_NONBLOCK) } == 0 {
        unsafe { snapshot(&folder)? }
    } else {
        null_mut()
    };
    loop {
        if unsafe { flock(fd, SHARED) } == 0 {
            return Ok((lock, old));
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_gpuarchiver_claim(dir: Id, fd: *mut i32) -> Id {
    if fd.is_null() {
        return null_mut();
    }
    unsafe {
        fd.write(-1);
    }
    let Some(p) = (unsafe { path(dir) }) else {
        return null_mut();
    };
    let Ok((lock, old)) = claim(&p) else {
        return null_mut();
    };
    unsafe {
        fd.write(lock.into_raw_fd());
    }
    old
}

// Recurse through already-opened descendants. Files and symlinks are unlinked
// as entries only. Reject another mount, excessive depth and replaced folders.
fn remove_dir(
    parent: &File,
    name: &CStr,
    folder: File,
    id: [u8; 16],
    depth: u32,
) -> io::Result<()> {
    if depth > 64 || identity(&folder)? != id {
        return Err(io::ErrorKind::InvalidData.into());
    }
    for entry in names(&folder)? {
        if let Ok(sub) = child(&folder, &entry) {
            let sub_id = identity(&sub)?;
            if sub_id[..8] != id[..8] {
                return Err(io::ErrorKind::InvalidData.into());
            }
            remove_dir(&folder, &entry, sub, sub_id, depth + 1)?;
        } else if unsafe { unlinkat(folder.as_raw_fd(), entry.as_ptr(), 0) } != 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::NotFound {
                return Err(e);
            }
        }
    }
    if identity(&child(parent, name)?)? != id {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if unsafe { unlinkat(parent.as_raw_fd(), name.as_ptr(), REMOVEDIR) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_gpuarchiver_remove(dir: Id, old: Id) -> i32 {
    let Some(path) = (unsafe { path(dir) }) else {
        return 0;
    };
    let Ok(parent) = root(&path) else { return 0 };
    let Ok(parent_id) = identity(&parent) else {
        return 0;
    };
    let count = unsafe { send!(old, c"count"; usize) };
    let mut removed = 0i32;
    for i in 0..count {
        // SAFETY: caller retains the snapshot throughout. NSData is immutable,
        // and names are copied and checked before being passed to openat.
        let record = unsafe { send!(old, c"objectAtIndex:", usize => i; Id) };
        if !unsafe {
            send!(record, c"isKindOfClass:", Id => objc_getClass(c"NSData".as_ptr()); bool)
        } {
            continue;
        }
        let n = unsafe { send!(record, c"length"; usize) };
        let bytes = unsafe { send!(record, c"bytes"; *const u8) };
        if bytes.is_null() || !(16 + PREFIX.len()..=1040).contains(&n) {
            continue;
        }
        let bytes = unsafe { core::slice::from_raw_parts(bytes, n) };
        let Some((id, name)) = bytes.split_first_chunk::<16>() else {
            continue;
        };
        if id[..8] != parent_id[..8] || !name.starts_with(PREFIX) || name.contains(&b'/') {
            continue;
        }
        let Ok(name) = CString::new(name) else {
            continue;
        };
        let Ok(folder) = child(&parent, &name) else {
            continue;
        };
        if remove_dir(&parent, &name, folder, *id, 0).is_ok() {
            removed = removed.saturating_add(1);
        }
    }
    removed
}
