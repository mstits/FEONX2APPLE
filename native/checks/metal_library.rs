//! Differential tests against the pinned Objective-C reference and the real GPU.
use super::*;
use std::ffi::CString;
use std::sync::atomic::Ordering;
use std::thread;

#[link(name = "Metal", kind = "framework")]
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn reference_lib(device: Id, compiler: Id, name: *const c_char, error: ErrorOut) -> Id;
    fn reference_bytes(name: *const c_char, len: *mut usize) -> *const c_void;
}

struct Pool(Id);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

unsafe fn functions(lib: Id) -> Id {
    assert!(!lib.is_null());
    unsafe {
        let names = send!(lib, c"functionNames"; Id);
        assert!(send!(names, c"count"; usize) > 0);
        names
    }
}

unsafe fn check_clear(library: Id) {
    unsafe {
        let functions = functions(library);
        assert!(send!(functions, c"containsObject:", Id => string(c"clr_vs"); bool));
        for slot in 0..8 {
            for ty in ["float", "uint", "int"] {
                let name = CString::new(format!("clr_fs_{slot}_{ty}")).unwrap();
                assert!(send!(functions, c"containsObject:", Id => string(&name); bool));
            }
        }
    }
}

#[test]
fn metal_libraries() {
    let _pool = Pool::new();
    // SAFETY: all calls use the public selectors for MTLDevice, MTL4Compiler,
    // MTLLibrary and Foundation arrays. Every borrowed value outlives its use.
    unsafe {
        let dev = Owned(MTLCreateSystemDefaultDevice());
        assert!(!dev.0.is_null());
        let descriptor =
            Owned(send!(objc_getClass(c"MTL4CompilerDescriptor".as_ptr()), c"new"; Id));
        let compiler = Owned(
            send!(dev.0, c"newCompilerWithDescriptor:error:", Id => descriptor.0, ErrorOut => null_mut(); Id),
        );
        assert!(!compiler.0.is_null());
        assert_eq!(SHADERS.len(), 23);
        let mut omitted = 991usize;
        for name in [core::ptr::null(), c"no_such_library".as_ptr()] {
            assert!(host_msl_lib(dev.0, compiler.0, name, null_mut()).is_null());
            assert!(host_msl_bytes(name, &mut omitted).is_null());
            assert_eq!(omitted, 991);
        }
        assert!(host_msl_lib(null_mut(), compiler.0, c"clear".as_ptr(), null_mut()).is_null());
        let mut identities = Vec::new();
        for shader in &SHADERS {
            let _iteration = Pool::new();
            let name = shader.name.as_ptr();
            let mut a = 0;
            let mut b = 0;
            let first = host_msl_bytes(name, &mut a);
            let second = reference_bytes(name, &mut b);
            assert!(!first.is_null() && !second.is_null());
            assert_eq!(a, b);
            assert_eq!(first, host_msl_bytes(name, null_mut()));
            assert!(shader.binary.starts_with(b"MTLB"));
            assert_eq!(
                shader.binary,
                std::slice::from_raw_parts(second.cast::<u8>(), b)
            );
            let mut err = null_mut();
            let lib = host_msl_lib(dev.0, compiler.0, name, &mut err);
            assert!(err.is_null());
            let reference = reference_lib(dev.0, compiler.0, name, &mut err);
            let original = functions(reference);
            assert!(send!(functions(lib), c"isEqualToArray:", Id => original; bool));
            let label = send!(lib, c"label"; Id);
            assert!(send!(label, c"isEqualToString:", Id => string(shader.name); bool));
            assert_eq!(lib, host_msl_lib(dev.0, null_mut(), name, null_mut()));
            identities.push(lib.addr());
        }
        assert_eq!(SOURCE_COMPILES.load(Ordering::Relaxed), 0);
        let start = Instant::now();
        thread::scope(|scope| {
            for _ in 0..4 {
                let expected = &identities;
                scope.spawn(move || {
                    let _pool = Pool::new();
                    let device = Owned(MTLCreateSystemDefaultDevice());
                    for _ in 0..200 {
                        for (shader, &identity) in SHADERS.iter().zip(expected) {
                            let result = host_msl_lib(
                                device.0,
                                null_mut(),
                                shader.name.as_ptr(),
                                null_mut(),
                            );
                            assert_eq!(result.addr(), identity);
                            assert!(!functions(result).is_null());
                        }
                    }
                });
            }
        });
        println!(
            "23 Metal libraries matched, 18,400 concurrent lookups plus function checks in {:?}",
            start.elapsed()
        );
        assert_eq!(SOURCE_COMPILES.load(Ordering::Relaxed), 0);
        let clear = lookup(c"clear").unwrap();
        check_clear(host_msl_lib(
            dev.0,
            compiler.0,
            clear.name.as_ptr(),
            null_mut(),
        ));
        for comp in [null_mut(), compiler.0] {
            let fallback = Shader::new(clear.name, clear.source, &[]);
            assert_eq!(fallback.bytes(), clear.source.to_bytes());
            let mut error = null_mut();
            let compiled = fallback.get(dev.0, comp, &mut error);
            check_clear(compiled);
            assert_eq!(compiled, fallback.get(dev.0, comp, null_mut()));
        }
        assert_eq!(SOURCE_COMPILES.load(Ordering::Relaxed), 2);
        // A compiler failure must propagate NSError and leave no cache entry.
        let invalid = Shader::new(c"invalid", c"#error intentional test error", &[]);
        for comp in [null_mut(), compiler.0] {
            let mut error = null_mut();
            assert!(invalid.get(dev.0, comp, &mut error).is_null());
            assert!(!error.is_null());
            assert!(!description(error).is_empty());
            assert!(invalid.cache.lock().unwrap().is_empty());
        }
        assert_eq!(SOURCE_COMPILES.load(Ordering::Relaxed), 4);
    }
}
