//! Load host-owned Metal libraries. The generated table owns both the prebuilt
//! metallibs and their source for a driver that cannot load the binary.
use core::ffi::{CStr, c_char, c_void};
use core::ptr::null_mut;
use std::io::Write;
use std::sync::{Mutex, Once};
use std::time::Instant;

pub(crate) type Id = *mut c_void;
pub(crate) type ErrorOut = *mut Id;

#[link(name = "objc")]
unsafe extern "C" {
    pub(crate) fn objc_getClass(name: *const c_char) -> Id;
    pub(crate) fn sel_registerName(name: *const c_char) -> Id;
    pub(crate) fn objc_msgSend();
    fn objc_release(object: Id);
    fn dispatch_data_create(bytes: *const u8, len: usize, queue: Id, destructor: Id) -> Id;
    fn dispatch_release(data: Id);
}

// objc_msgSend must use the exact method signature at each call site on arm64.
// As in the Metal headers, Id arguments are borrowed and new* methods return +1.
macro_rules! send {
    ($target:expr, $selector:literal $(, $ty:ty => $arg:expr)* ; $result:ty) => {{
        let invoke: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($target, sel_registerName($selector.as_ptr()) $(, $arg)*)
    }};
}

#[cfg(feo_host_msl)]
pub(crate) use send;
pub(crate) struct Owned(pub(crate) Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) };
    }
}
struct Library {
    device: usize,
    object: Owned,
}
// SAFETY: MTLLibrary is thread safe and retains its MTLDevice. A cache entry
// keeps its own +1 reference for the process lifetime, including across pools.
unsafe impl Send for Library {}

struct Shader {
    name: &'static CStr,
    source: &'static CStr,
    binary: &'static [u8],
    cache: Mutex<Vec<Library>>,
}

include!(env!("FEO_MSL_TABLE"));

fn lookup(name: &CStr) -> Option<&'static Shader> {
    SHADERS
        .binary_search_by(|s| s.name.cmp(name))
        .ok()
        .map(|i| &SHADERS[i])
}

pub(crate) unsafe fn string(value: &CStr) -> Id {
    unsafe {
        send!(objc_getClass(c"NSString".as_ptr()), c"stringWithUTF8String:", *const c_char => value.as_ptr(); Id)
    }
}

unsafe fn description(error: Id) -> String {
    unsafe {
        let description = send!(error, c"localizedDescription"; Id);
        let text = send!(description, c"UTF8String"; *const c_char);
        if text.is_null() {
            return String::from("unknown error");
        }
        CStr::from_ptr(text).to_string_lossy().into_owned()
    }
}

impl Shader {
    const fn new(name: &'static CStr, source: &'static CStr, binary: &'static [u8]) -> Self {
        Self {
            name,
            source,
            binary,
            cache: Mutex::new(Vec::new()),
        }
    }

    fn bytes(&self) -> &'static [u8] {
        if self.binary.is_empty() {
            self.source.to_bytes()
        } else {
            self.binary
        }
    }

    // Both APIs take borrowed inputs. Pass the caller's NSError slot only to
    // the final attempt, so a recovered binary error never escapes.
    unsafe fn compile(&self, device: Id, compiler: Id, error: ErrorOut) -> Owned {
        #[cfg(test)]
        SOURCE_COMPILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            let source = string(self.source);
            if compiler.is_null() {
                Owned(
                    send!(device, c"newLibraryWithSource:options:error:", Id => source, Id => null_mut(), ErrorOut => error; Id),
                )
            } else {
                let desc =
                    Owned(send!(objc_getClass(c"MTL4LibraryDescriptor".as_ptr()), c"new"; Id));
                send!(desc.0, c"setSource:", Id => source; ());
                Owned(
                    send!(compiler, c"newLibraryWithDescriptor:error:", Id => desc.0, ErrorOut => error; Id),
                )
            }
        }
    }

    unsafe fn load(&self, device: Id, compiler: Id, error: ErrorOut) -> Owned {
        let mut binary_error = null_mut();
        if !self.binary.is_empty() {
            // A NULL destructor selects libdispatch's copying initializer.
            // No hand-built block ABI and no ownership transfer of static data.
            unsafe {
                let data = dispatch_data_create(
                    self.binary.as_ptr(),
                    self.binary.len(),
                    null_mut(),
                    null_mut(),
                );
                if !data.is_null() {
                    let library = Owned(
                        send!(device, c"newLibraryWithData:error:", Id => data, ErrorOut => &mut binary_error; Id),
                    );
                    dispatch_release(data);
                    if !library.0.is_null() {
                        return library;
                    }
                }
            }
        }
        let start = Instant::now();
        let library = unsafe { self.compile(device, compiler, error) };
        let _ = writeln!(
            std::io::stderr(),
            "[dm] [msl] [RED] host shader library {} {}: compiled from its source in {:.1} ms{}",
            self.name.to_string_lossy(),
            if self.binary.is_empty() {
                String::from("was not compiled when the host was built (no Metal toolchain)")
            } else {
                format!("did not load ({})", unsafe { description(binary_error) })
            },
            start.elapsed().as_secs_f64() * 1000.0,
            if library.0.is_null() {
                " and failed"
            } else {
                ""
            }
        );
        library
    }

    unsafe fn get(&self, device: Id, compiler: Id, error: ErrorOut) -> Id {
        let key = device.addr();
        let cache = || self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = cache().iter().find(|entry| entry.device == key) {
            return found.object.0;
        }
        // No locks across Metal calls. If two threads race the loser releases
        // its extra library after the lock is dropped.
        let object = unsafe { self.load(device, compiler, error) };
        let result = object.0;
        if result.is_null() {
            return result;
        }
        unsafe { send!(result, c"setLabel:", Id => string(self.name); ()) };
        let mut entries = cache();
        if let Some(found) = entries.iter().find(|entry| entry.device == key) {
            return found.object.0;
        }
        entries.push(Library {
            device: key,
            object,
        });
        result
    }
}

/// The host supplies a borrowed MTLDevice, optional MTL4Compiler, terminated
/// name and optional autoreleasing NSError output. The return value is +0.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn host_msl_lib(
    device: Id,
    compiler: Id,
    name: *const c_char,
    error: ErrorOut,
) -> Id {
    if device.is_null() || name.is_null() {
        return null_mut();
    }
    static ANNOUNCE: Once = Once::new();
    ANNOUNCE.call_once(|| {
        let _ = writeln!(
            std::io::stderr(),
            "[dm] [msl] host shader libraries: {}, compiled for macosx by {}",
            SHADERS.len(),
            COMPILER
        );
    });
    let name = unsafe { CStr::from_ptr(name) };
    let Some(shader) = lookup(name) else {
        let name = name.to_string_lossy();
        let _ = writeln!(
            std::io::stderr(),
            "[dm] [msl] [RED] no host shader library {name} (dm/gfx/msl/{name}.metal)"
        );
        return null_mut();
    };
    unsafe { shader.get(device, compiler, error) }
}

/// Caller supplies a NUL-terminated name and optional writable length slot.
/// The returned bytes belong to the process and are never freed.
#[unsafe(no_mangle)]
unsafe extern "C" fn host_msl_bytes(name: *const c_char, length: *mut usize) -> *const c_void {
    if name.is_null() {
        return core::ptr::null();
    }
    let Some(shader) = lookup(unsafe { CStr::from_ptr(name) }) else {
        return core::ptr::null();
    };
    let bytes = shader.bytes();
    if !length.is_null() {
        unsafe { length.write(bytes.len()) };
    }
    bytes.as_ptr().cast()
}

#[cfg(test)]
static SOURCE_COMPILES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
#[path = "checks/metal_library.rs"]
mod tests;
