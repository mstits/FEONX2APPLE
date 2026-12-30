//! Compare the Mach-O album registrations using generated RGBA planes.
//! No screen capture, applet or sharing backend is involved.
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    fs,
    path::Path,
    ptr::null,
};

type P = *const u8;
type Save = unsafe extern "C" fn(P, usize, i32, i32, i32) -> u32;
type SaveUsers = unsafe extern "C" fn(P, usize, i32, i32, i32, P, i32) -> u32;
type Share = unsafe extern "C" fn(P, usize, i32, i32, i32, P, P) -> u32;
type ShareId = unsafe extern "C" fn(*mut u8, P, usize, i32, i32, P, P) -> u32;

#[repr(C)]
struct Entry {
    name: *const c_char,
    handler: *const c_void,
    reason: *const c_char,
    alias: *const c_char,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: P,
        segment: *const c_char,
        section: *const c_char,
        len: *mut usize,
    ) -> *const Entry;
}

fn services() -> BTreeMap<&'static str, *const c_void> {
    let mut size = 0;
    let mut names = BTreeMap::new();
    let mut entries = BTreeMap::new();
    // SAFETY: each binary links just the ten album registrations.
    unsafe {
        let ptr = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        );
        assert!(ptr.is_aligned() && !ptr.is_null());
        assert_eq!(size, 10 * size_of::<Entry>());
        for e in std::slice::from_raw_parts(ptr, 10) {
            assert!(!e.name.is_null() && !e.reason.is_null());
            assert!(e.alias.is_null() && !e.handler.is_null());
            let name = CStr::from_ptr(e.name).to_str().unwrap();
            assert!(names.insert(name, e).is_none());
        }
        for pair in include_str!(env!("FEO_ALBUM_NAMES")).lines() {
            let (id, name) = pair.split_once(' ').unwrap();
            let e = names.remove(name).unwrap();
            println!("{name} {:?}", CStr::from_ptr(e.reason));
            assert!(entries.insert(id, e.handler).is_none());
        }
    }
    assert!(names.is_empty());
    entries
}

thread_local! {
    static STACK: Cell<usize> = const { Cell::new(0) };
    static ENTERED: Cell<usize> = const { Cell::new(0) };
}
fn sp() -> usize {
    let addr: usize;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) addr, options(nostack, nomem)) };
    addr
}
fn guest(addr: usize) -> bool {
    STACK.get() != 0 && STACK.get().abs_diff(addr) < 65536
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    if guest(addr) {
        ENTERED.set(ENTERED.get() + 1);
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_game_app_title_id() -> *const c_char {
    assert!(!guest(sp()));
    c"0000000000000123".as_ptr()
}

#[cfg(album_failure)]
thread_local! {
    static ERROR: Cell<i32> = const { Cell::new(0) };
}

// Fail the real destination's last step, without filling a volume.
#[cfg(album_failure)]
#[unsafe(no_mangle)]
extern "C" fn CGImageDestinationFinalize(dst: *mut c_void) -> u8 {
    unsafe extern "C" {
        fn __error() -> *mut i32;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    assert!(!guest(sp()));
    // Finish the framework's internal scratch file before reporting the
    // failure. Otherwise ImageIO can leave its own stale temporary file.
    let next = std::ptr::without_provenance_mut(usize::MAX);
    let function = unsafe { dlsym(next, c"CGImageDestinationFinalize".as_ptr()) };
    assert!(!function.is_null());
    let finalize = unsafe {
        std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> u8>(function)
    };
    assert_ne!(unsafe { finalize(dst) }, 0);
    let err = ERROR.replace(0);
    assert_ne!(err, 0);
    unsafe { *__error() = err };
    0
}

#[cfg(album_failure)]
fn saves(save: Save, root: &Path) {
    let data = vec![0x62u8; 1280 * 720 * 4];
    for orientation in 0..4 {
        for (err, result) in [(28, 0xced6), (69, 0xced6), (5, 0xcad6)] {
            ERROR.set(err);
            let value = unsafe { save(data.as_ptr(), data.len(), 0, orientation, 0) };
            assert_eq!(ERROR.get(), 0);
            assert_eq!(value, result, "orientation {orientation}, errno {err}");
            assert_eq!(fs::read_dir(root).unwrap().count(), 0);
            println!("encoder failure {orientation} {err} {value}");
        }
    }
}

#[cfg(album_normal)]
fn pixel(x: usize, y: usize, seed: usize) -> [u8; 4] {
    [seed as u8, x as u8, (y ^ (x >> 3)) as u8, (x ^ y) as u8]
}

#[cfg(album_normal)]
fn saves(save: Save, root: &Path) {
    use std::{ffi::CString, ptr::null_mut, sync::Barrier};
    unsafe extern "C" {
        fn read_png_rgba(
            path: *const c_char,
            w: &mut usize,
            h: &mut usize,
            data: &mut *mut u8,
        ) -> i32;
        fn free(data: *mut u8);
    }

    // Each writer has a unique red channel. Validate output independent of
    // scheduling and local timestamp without keeping any captured files.
    let barrier = Barrier::new(8);
    std::thread::scope(|scope| {
        for seed in 0..8usize {
            let barrier = &barrier;
            scope.spawn(move || {
                let (w, h) = if seed < 4 { (1280, 720) } else { (1920, 1080) };
                // Deliberately unaligned input and surplus bytes after the image.
                let mut data = vec![0x93; 1 + w * h * 4 + seed];
                for y in 0..h {
                    for x in 0..w {
                        let pos = 1 + (y * w + x) * 4;
                        data[pos..pos + 4].copy_from_slice(&pixel(x, y, seed));
                    }
                }
                barrier.wait();
                STACK.set(if seed & 1 == 0 { 0 } else { sp() });
                let result = unsafe {
                    save(
                        data[1..].as_ptr(),
                        data.len() - 1,
                        (seed / 4) as i32,
                        (seed % 4) as i32,
                        7,
                    )
                };
                assert_eq!(result, 0);
                assert_eq!(ENTERED.get(), seed & 1);
            });
        }
    });
    let mut found = [false; 8];
    for file in fs::read_dir(root).unwrap() {
        let path = file.unwrap().path();
        assert_eq!(path.extension().unwrap(), "png");
        assert!(
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .contains("_0000000000000123")
        );
        let name = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        let (mut width, mut height, mut raw) = (0, 0, null_mut());
        assert_eq!(
            unsafe { read_png_rgba(name.as_ptr(), &mut width, &mut height, &mut raw) },
            1
        );
        assert!(!raw.is_null() && width > 0 && height > 0);
        // SAFETY: the pinned decoder returns a width*height RGBA allocation.
        let decoded = unsafe { std::slice::from_raw_parts(raw.cast::<[u8; 4]>(), width * height) };
        let seed = decoded[0][0] as usize;
        assert!(!found[seed]);
        found[seed] = true;
        let (w, h) = if seed < 4 { (1280, 720) } else { (1920, 1080) };
        assert_eq!(
            (width, height),
            if seed.is_multiple_of(2) {
                (w, h)
            } else {
                (h, w)
            }
        );
        for y in 0..h {
            for x in 0..w {
                let (u, v) = match seed % 4 {
                    0 => (x, y),
                    1 => (h - 1 - y, x),
                    2 => (w - 1 - x, h - 1 - y),
                    _ => (y, w - 1 - x),
                };
                let mut want = pixel(x, y, seed);
                want[3] = 255;
                assert_eq!(decoded[v * width + u], want);
            }
        }
        unsafe { free(raw) };
        fs::remove_file(path).unwrap();
    }
    assert!(found.into_iter().all(|v| v));
}

fn main() {
    let root = std::env::var_os("DM_ALBUM_DIR").unwrap();
    let root = Path::new(&root);
    assert!(root.starts_with(std::env::temp_dir()) && !root.exists());
    let table = services();
    // Function signatures and short names come from the pinned service ABI.
    macro_rules! get {
        ($key:literal, $ty:ty) => {
            unsafe { std::mem::transmute::<*const c_void, $ty>(table[$key]) }
        };
    }
    let init = get!("Init", unsafe extern "C" fn());
    let fini = get!("Fini", unsafe extern "C" fn());
    let save = get!("Save", Save);
    let plain = get!(
        "SaveNoOrient",
        unsafe extern "C" fn(P, usize, i32, i32) -> u32
    );
    let users = get!("SaveUsers", SaveUsers);
    let share = get!("Share", Share);
    let share_id = get!("ShareId", ShareId);
    let share_url = get!("ShareUrl", unsafe extern "C" fn(*mut u8, usize, P) -> u32);
    let show = get!("Show", unsafe extern "C" fn() -> u32);
    let current = get!("SaveCur", unsafe extern "C" fn(i32) -> u32);
    let buf = vec![0x89u8; 1920 * 1080 * 4];
    for guarded in [false, true] {
        STACK.set(if guarded { sp() } else { 0 });
        ENTERED.set(0);
        for i in 0..256usize {
            let size = i % 2;
            let bytes = if size == 0 {
                1280 * 720 * 4
            } else {
                1920 * 1080 * 4
            };
            let len = bytes - 1 - i * 7919 % bytes;
            let p = if i % 11 == 0 { null() } else { buf.as_ptr() };
            let report = (i as i32).wrapping_mul(0x4d30491);
            let invalid = if i % 3 == 0 {
                -1 - i as i32
            } else {
                4 + i as i32
            };
            let mut id = [0x91; 32];
            let mut url = [0x87; 32];
            let n = i % url.len();
            let target = if i % 13 == 0 {
                std::ptr::null_mut()
            } else {
                url.as_mut_ptr()
            };
            let results = unsafe {
                init();
                let values = [
                    plain(p, len, size as i32, report),
                    save(p, bytes, size as i32, invalid, report),
                    users(p, bytes, invalid, (i % 4) as i32, report, null(), 0),
                    share(p, len, size as i32, (i % 4) as i32, report, null(), null()),
                    share_id(id.as_mut_ptr(), p, len, size as i32, report, null(), null()),
                    share_url(target, n, id.as_ptr()),
                    show(),
                    current(report),
                ];
                fini();
                values
            };
            assert_eq!(
                results,
                [0xccd6, 0xccd6, 0xccd6, 0x2a2, 0x2a2, 0x2a2, 0x2a2, 0x2a2]
            );
            assert_eq!(id, [0x91; 32]);
            assert_eq!(url[0], if !target.is_null() && n != 0 { 0 } else { 0x87 });
            assert_eq!(&url[1..], &[0x87; 31]);
            println!("{guarded} {i} {results:?} {}", url[0]);
        }
        assert_eq!(ENTERED.get(), if guarded { 256 * 10 } else { 0 });
        assert!(!root.exists());
    }
    saves(save, root);
}
