//! macOS NSFileCoordinator adapter for the host's transactional save store.
//! Derived from nxnative save_sync_apple.m (see LICENSE and NOTICE). The
//! POSIX callbacks perform identity checks, locking and atomic replacement.
use core::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, null_mut},
};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
    time::{Duration, Instant},
};

type Id = *mut c_void;
type Text = *const c_char;
const EIO: i32 = 5;
const EINVAL: i32 = 22;
const REPLACING: usize = 1 << 3; // NSFileCoordinatorWritingForReplacing

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct CloudId {
    pub(crate) present: i32,
    reserved: i32,
    pub(crate) dev: u64,
    pub(crate) ino: u64,
    pub(crate) size: i64,
    pub(crate) mtime_sec: i64,
    pub(crate) mtime_nsec: i64,
}
const _: () = assert!(size_of::<CloudId>() == 48);

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    static NSURLUbiquitousItemDownloadingErrorKey: Id;
}
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: Text) -> Id;
    fn sel_registerName(name: Text) -> Id;
    fn objc_msgSend();
    fn objc_release(o: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}
unsafe extern "C" {
    static _NSConcreteStackBlock: [Id; 32];
    fn __error() -> *mut i32;
    fn ss_fetch_copy(cloud: Text, local: Text, id: *mut CloudId) -> i32;
    fn ss_store_conditional(local: Text, cloud: Text, expected: *const CloudId) -> i32;
}

// Use the selector's concrete arm64 signature for every Objective-C message.
macro_rules! send {
    ($target:expr, $selector:literal $(, $ty:ty => $arg:expr)* ; $ret:ty) => {{
        let invoke: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $ret =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($target, sel_registerName($selector.as_ptr()) $(, $arg)*)
    }};
}

struct Coordinator(Id);
impl Drop for Coordinator {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) };
    }
}

unsafe fn reason(error: Id) -> String {
    unsafe {
        let description = send!(error,c"localizedDescription";Id);
        let bytes = send!(description,c"UTF8String";Text);
        if bytes.is_null() {
            return "no reason given".into();
        }
        CStr::from_ptr(bytes).to_string_lossy().into_owned()
    }
}

fn listed(path: &Path) -> Result<bool, i32> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.raw_os_error().unwrap_or(EIO)),
    }
}

// A placeholder is an existing cloud save, even when the data hasn't
// downloaded. Never report it as missing or authorize an unguarded write.
unsafe fn available(cloud: &Path, url: Id) -> Result<bool, i32> {
    if listed(cloud)? {
        return Ok(true);
    }
    let mut name = OsString::from(".");
    name.push(cloud.file_name().ok_or(EINVAL)?);
    name.push(".icloud");
    if !listed(&cloud.with_file_name(name))? {
        return Ok(false);
    }
    let start = Instant::now();
    unsafe {
        let manager = send!(objc_getClass(c"NSFileManager".as_ptr()), c"defaultManager";Id);
        let mut error = null_mut();
        if !send!(manager, c"startDownloadingUbiquitousItemAtURL:error:",Id=>url,*mut Id=>&mut error;bool)
        {
            let _ = writeln!(
                std::io::stderr(),
                "[dm] save sync: iCloud declined download ({}), trying coordinated read",
                reason(error)
            );
            return Ok(true);
        }
        while !listed(cloud)? {
            let mut failed: Id = null_mut();
            send!(url,c"removeAllCachedResourceValues";());
            send!(url,c"getResourceValue:forKey:error:",*mut Id=>&mut failed,Id=>NSURLUbiquitousItemDownloadingErrorKey,*mut Id=>null_mut();bool);
            if !failed.is_null() || start.elapsed() >= Duration::from_secs(60) {
                let _ = writeln!(
                    std::io::stderr(),
                    "[dm] save sync: cloud save unavailable after {:.1} s: {}",
                    start.elapsed().as_secs_f64(),
                    reason(failed)
                );
                return Err(EIO);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    let _ = writeln!(
        std::io::stderr(),
        "[dm] save sync: cloud save downloaded in {:.1} s",
        start.elapsed().as_secs_f64()
    );
    Ok(true)
}

#[derive(Clone, Copy)]
enum Access {
    Fetch(*mut CloudId),
    Store(*const CloudId),
}
struct Request {
    operation: Access,
    local: Text,
    result: Result<i32, i32>,
}

// Apple Blocks ABI. Both coordinator methods are synchronous and mark the
// accessor NS_NOESCAPE. Capturing one pointer needs no copy/dispose helpers.
#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
}
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Block, Id),
    descriptor: *const Descriptor,
    request: *mut Request,
}
static DESCRIPTOR: Descriptor = Descriptor {
    reserved: 0,
    size: size_of::<Block>(),
};

unsafe extern "C" fn access(block: *const Block, url: Id) {
    // SAFETY: NSFileCoordinator calls this once before returning. Only the
    // accessor touches the request until the coordination method completes.
    unsafe {
        let request = &mut *(*block).request;
        let resolved = send!(url,c"fileSystemRepresentation";Text);
        if resolved.is_null() {
            return;
        }
        let result = match request.operation {
            Access::Fetch(id) => ss_fetch_copy(resolved, request.local, id),
            Access::Store(expected) => ss_store_conditional(request.local, resolved, expected),
        };
        request.result = if result < 0 {
            Err(*__error())
        } else {
            Ok(result)
        };
    }
}

unsafe fn coordinate(cloud: Text, local: Text, operation: Access) -> Result<i32, i32> {
    if cloud.is_null() || local.is_null() {
        return Err(EINVAL);
    }
    // SAFETY: the caller provides NUL-terminated paths. Objective-C objects
    // are borrowed within the surrounding autorelease pool, except for the
    // coordinator which we allocate and release ourselves.
    unsafe {
        let name =
            send!(objc_getClass(c"NSString".as_ptr()),c"stringWithUTF8String:",Text=>cloud;Id);
        if name.is_null() {
            return Err(EINVAL);
        }
        let url = send!(objc_getClass(c"NSURL".as_ptr()),c"fileURLWithPath:",Id=>name;Id);
        if url.is_null() {
            return Err(EINVAL);
        }
        let path = Path::new(OsStr::from_bytes(CStr::from_ptr(cloud).to_bytes()));
        if matches!(operation, Access::Fetch(_)) && !available(path, url)? {
            return Ok(0);
        }
        let alloc = send!(objc_getClass(c"NSFileCoordinator".as_ptr()),c"alloc";Id);
        let coord = Coordinator(send!(alloc,c"initWithFilePresenter:",Id=>null_mut();Id));
        if coord.0.is_null() {
            return Err(EIO);
        }
        let mut request = Request {
            operation,
            local,
            result: Err(EIO),
        };
        let block = Block {
            isa: ptr::addr_of!(_NSConcreteStackBlock).cast(),
            flags: 0,
            reserved: 0,
            invoke: access,
            descriptor: &DESCRIPTOR,
            request: &mut request,
        };
        let mut error: Id = null_mut();
        match operation {
            Access::Fetch(_) => {
                send!(coord.0,c"coordinateReadingItemAtURL:options:error:byAccessor:",
                Id=>url,usize=>0,*mut Id=>&mut error,*const Block=>&block;())
            }
            Access::Store(_) => {
                send!(coord.0,c"coordinateWritingItemAtURL:options:error:byAccessor:",
                Id=>url,usize=>REPLACING,*mut Id=>&mut error,*const Block=>&block;())
            }
        }
        if !error.is_null() {
            let _ = writeln!(
                std::io::stderr(),
                "[dm] [RED] save sync: coordinating {} failed: {}",
                path.display(),
                reason(error)
            );
            return Err(EIO);
        }
        request.result
    }
}

unsafe fn run(cloud: Text, local: Text, operation: Access) -> i32 {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let result = coordinate(cloud, local, operation);
        objc_autoreleasePoolPop(pool);
        match result {
            Ok(n) => n,
            Err(code) => {
                *__error() = if code == 0 { EIO } else { code };
                -1
            }
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_save_sync_fetch(
    cloud: Text,
    local: Text,
    id: *mut CloudId,
) -> i32 {
    if !id.is_null() {
        unsafe {
            id.write(CloudId::default());
        }
    }
    unsafe { run(cloud, local, Access::Fetch(id)) }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_save_sync_store(
    local: Text,
    cloud: Text,
    expected: *const CloudId,
) -> i32 {
    if expected.is_null() {
        unsafe {
            *__error() = EINVAL;
        }
        return -1;
    }
    unsafe { run(cloud, local, Access::Store(expected)) }
}

// Device backup exclusion only applies on iOS.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_save_backup_exclude(_dir: Text) {}
