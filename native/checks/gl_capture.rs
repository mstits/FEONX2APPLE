//! Synthetic compiler and share-group operations for the pin and Rust adapter.
//! Each executable emits the same observable trace, compared by the shell.
#[cfg(adapted)]
#[path = "../gl_capture.rs"]
mod gl_capture;
#[cfg(adapted)]
#[path = "../gl_shader.rs"]
mod gl_shader;
use std::{
    env,
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

type Text = *const c_char;
type Ptr = *mut c_void;
unsafe extern "C" {
    fn __error() -> *mut i32;
    fn check_spawn(attr: *const Ptr, env: *mut *mut c_char);
    fn capture(
        directory: Text,
        compiler: Text,
        key: Text,
        src: Text,
        size: usize,
        frag: i32,
        ready: i32,
    ) -> Ptr;
    fn snapshot();
    fn change_context();
    fn reset_objects(verbose: i32);
    fn glCreateShader(kind: u32) -> u32;
    fn glCreateProgram() -> u32;
    fn glIsProgram(id: u32) -> u32;
    fn glAttachShader(pr: u32, sh: u32);
    fn glDetachShader(pr: u32, sh: u32);
    fn glDeleteShader(sh: u32);
    fn glDeleteProgram(pr: u32);
    fn glUseProgram(pr: u32);
}

static MODE: AtomicUsize = AtomicUsize::new(0);
static SPAWNED: AtomicUsize = AtomicUsize::new(0);
static WAITS: AtomicUsize = AtomicUsize::new(0);
static COMPILER: &CStr = c"tools/capture compiler";

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_gl_spawn(
    pid: *mut i32,
    file: Text,
    actions: *const Ptr,
    attr: *const Ptr,
    args: *const Text,
    envp: *mut *mut c_char,
) -> i32 {
    assert!(actions.is_null());
    unsafe { check_spawn(attr, envp) };
    let arg = |i| unsafe { CStr::from_ptr(*args.add(i)) };
    let python = env::var_os("DM_GL_CAPTURE_PYTHON").unwrap_or_else(|| "python3".into());
    assert_eq!(unsafe { CStr::from_ptr(file) }, arg(0));
    assert_eq!(arg(0).to_bytes(), python.as_bytes());
    assert_eq!(arg(1), COMPILER);
    assert_eq!(arg(2), c"--capture-shader");
    assert!(unsafe { (*args.add(6)).is_null() });
    let stage = arg(3).to_str().unwrap();
    assert!(matches!(stage, "vert" | "frag"));
    let source = Path::new(OsStr::from_bytes(arg(4).to_bytes()));
    let text = fs::read(source).unwrap();
    assert!(text.starts_with(b"// synthetic"));
    let work = Path::new(OsStr::from_bytes(arg(5).to_bytes()));
    let filename = source.file_name().unwrap().to_str().unwrap();
    let key = &filename[..16];
    let final_path = source.with_file_name(format!("{key}.{stage}"));
    if filename.ends_with(".tmp") {
        assert_eq!(
            filename,
            format!("{key}.{stage}.{}.tmp", std::process::id())
        );
        assert!(!final_path.exists());
    } else {
        assert_eq!(source, final_path);
    }
    assert!(
        work.is_dir()
            && work
                .file_name()
                .unwrap()
                .as_bytes()
                .starts_with(b"gl-shader.")
    );
    let mode = MODE.load(Relaxed);
    SPAWNED.fetch_add(1, Relaxed);
    WAITS.store(0, Relaxed);
    if mode == 1 {
        return 2;
    }
    if mode == 14 {
        fs::create_dir(&final_path).unwrap();
    }
    let abi = if mode == 5 { 6 } else { 5 };
    let key = if mode == 7 { "ffffffffffffffff" } else { key };
    let stage = if mode != 8 {
        stage
    } else if stage == "vert" {
        "frag"
    } else {
        "vert"
    };
    if mode != 6 {
        let row = format!(
            "# GL shader ABI {abi}\n{key}\t{stage}\tr:0:1 d:1 a:a=0:vec3 u:b=0:float:0:0\n"
        );
        fs::write(work.join("gl_shaders.tsv"), row).unwrap();
    }
    if mode != 9 {
        fs::write(work.join("gl_shaders.metallib"), []).unwrap();
    }
    unsafe { pid.write(107) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_gl_wait(pid: i32, status: *mut i32, flags: i32) -> i32 {
    assert_eq!((pid, flags), (107, 0));
    let tries = WAITS.fetch_add(1, Relaxed);
    let result = match MODE.load(Relaxed) {
        2 => 15,
        3 => 7 << 8,
        4 if tries < 2 => {
            unsafe { *__error() = 4 };
            return -1;
        }
        18 => {
            unsafe { *__error() = 10 };
            return -1;
        }
        _ => 0,
    };
    unsafe { status.write(result) };
    pid
}

fn captures(root: &Path) {
    let dir = root.join("capture directory");
    fs::create_dir(&dir).unwrap();
    let tmp = CString::new(dir.as_os_str().as_bytes()).unwrap();
    let missing = CString::new(dir.join("missing").as_os_str().as_bytes()).unwrap();
    let long = CString::new(vec![b'x'; 1025]).unwrap();
    for i in 0..640usize {
        let mode = i % 20;
        MODE.store(mode, Relaxed);
        let key = CString::new(format!("{i:016x}")).unwrap();
        let mut source = format!("// synthetic {i}").into_bytes();
        source.extend_from_slice(&[0, 0x82, 0xff]);
        let compiler = if mode == 12 {
            std::ptr::null()
        } else {
            COMPILER.as_ptr()
        };
        let directory = match mode {
            16 => &missing,
            17 => &long,
            _ => &tmp,
        };
        let bytes = if mode == 10 { 0 } else { source.len() };
        let ready = i32::from(mode == 11);
        let invoke = |frag| unsafe {
            capture(
                directory.as_ptr(),
                compiler,
                key.as_ptr(),
                source.as_ptr().cast(),
                bytes,
                frag,
                ready,
            )
        };
        let frag = (i / 20 % 2) as i32;
        let stage = if frag == 0 { "vert" } else { "frag" };
        let path = dir.join(format!("{i:016x}.{stage}"));
        let existing = i / 40 % 2 == 1 && !matches!(mode, 10 | 14 | 16 | 17);
        if existing {
            fs::write(&path, b"// synthetic existing").unwrap();
        }
        let before = SPAWNED.load(Relaxed);
        let first = invoke(frag);
        let success = matches!(mode, 0 | 4 | 13 | 14 | 15 | 19);
        assert_eq!(!first.is_null(), success);
        assert_eq!(
            SPAWNED.load(Relaxed) - before,
            usize::from(!matches!(mode, 10..=12 | 16 | 17))
        );
        if mode == 14 {
            assert!(path.is_dir());
            fs::remove_dir(&path).unwrap();
        } else if matches!(mode, 10 | 16 | 17) {
            assert!(!path.exists());
        } else {
            let expected = if existing {
                b"// synthetic existing".as_slice()
            } else {
                &source
            };
            assert_eq!(fs::read(&path).unwrap(), expected);
            fs::remove_file(&path).unwrap();
        }
        if success {
            let n = SPAWNED.load(Relaxed);
            MODE.store(0, Relaxed);
            assert_eq!(first, invoke(frag));
            assert_eq!(n, SPAWNED.load(Relaxed));
            fs::remove_file(&path).unwrap();
            let second = invoke(1 - frag);
            assert!(!second.is_null() && second != first);
            assert_eq!(n + 1, SPAWNED.load(Relaxed));
            let opposite = if frag == 0 { "frag" } else { "vert" };
            fs::remove_file(dir.join(format!("{i:016x}.{opposite}"))).unwrap();
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }
    fs::remove_dir(dir).unwrap();
    assert!(!fs::read_dir(root).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .as_bytes()
            .starts_with(b"gl-shader.")
    }));
    unsafe { reset_objects(0) };
}

fn lifetime() {
    let mut seed = 0x3715abf2u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed >> 8
    };
    for i in 0..512 {
        unsafe {
            reset_objects(i % 2);
            let p = glCreateProgram();
            let q = glCreateProgram();
            let v = glCreateShader(0x8b31);
            let replace = glCreateShader(0x8b31);
            let f = glCreateShader(0x8b30);
            let other = glCreateShader(0x8dd9);
            for id in [v, f, other] {
                glAttachShader(p, id);
                glAttachShader(q, id);
            }
            glDeleteShader(v);
            glAttachShader(p, v);
            snapshot();
            glAttachShader(p, replace);
            glDetachShader(q, v);
            glUseProgram(p);
            change_context();
            glUseProgram(p);
            glDeleteProgram(p);
            snapshot();
            glUseProgram(f);
            snapshot();
            glUseProgram(q);
            snapshot();
            change_context();
            glUseProgram(0);
            snapshot();
            assert_eq!(glIsProgram(p), 0);
            assert_eq!(glIsProgram(q), 1);
            glDeleteShader(f);
            for _ in 0..56 {
                let a = next() % 12;
                let b = next() % 12;
                match next() % 10 {
                    0 => {
                        glCreateShader([0x8b30, 0x8b31, 0x8dd9][(a % 3) as usize]);
                    }
                    1 => {
                        glCreateProgram();
                    }
                    2 => glDeleteShader(a),
                    3 => glDeleteProgram(a),
                    4 => glAttachShader(a, b),
                    5 => glDetachShader(a, b),
                    6 => glUseProgram(a),
                    7 => change_context(),
                    8 => glAttachShader(q, b),
                    _ => glDetachShader(q, b),
                }
                snapshot();
            }
        }
    }
    unsafe { reset_objects(0) };
}

fn main() {
    let tmp = PathBuf::from(env::var_os("TMPDIR").unwrap());
    captures(&tmp);
    lifetime();
    println!(
        "GL capture: 640 synthetic captures, 512 shared-context lifetimes, {} compiler requests",
        SPAWNED.load(Relaxed)
    );
}
