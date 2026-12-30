//! Exercise both NSFileCoordinator adapters with private local files only.
//! No cloud account, game files or real save locations are used.
#[path = "../save_location.rs"]
mod native;
use native::CloudId;
use std::{
    env,
    ffi::{CString, c_char},
    fs,
    os::macos::fs::MetadataExt,
    path::{Path, PathBuf},
    ptr,
    sync::Barrier,
};

type Text = *const c_char;
unsafe extern "C" {
    fn ref_front_save_sync_fetch(cloud: Text, local: Text, id: *mut CloudId) -> i32;
    fn ref_front_save_sync_store(local: Text, cloud: Text, expected: *const CloudId) -> i32;
    fn ref_front_save_backup_exclude(path: Text);
    fn __error() -> *mut i32;
    fn alarm(seconds: u32) -> u32;
}

fn name(path: &Path) -> CString {
    CString::new(path.as_os_str().as_encoded_bytes()).unwrap()
}

fn exercise(root: &Path, i: usize, rust: bool) {
    let fetch = if rust {
        native::front_save_sync_fetch
    } else {
        ref_front_save_sync_fetch
    };
    let store = if rust {
        native::front_save_sync_store
    } else {
        ref_front_save_sync_store
    };
    let folder = root.join(format!("test {i} {rust}"));
    fs::create_dir(&folder).unwrap();
    let destination = folder.join("target-試験");
    let input = folder.join("input");
    let output = folder.join("output");
    let cloud = name(&destination);
    let source = name(&input);
    let copy = name(&output);
    let mut id = CloudId::default();
    id.present = 42;
    id.ino = 17;
    let data = format!("private demonstration {i}");
    fs::write(&input, &data).unwrap();
    unsafe {
        assert_eq!(fetch(cloud.as_ptr(), copy.as_ptr(), &mut id), 0);
        assert_eq!((id.present, id.ino), (0, 0));
        assert!(!output.exists());
        if i.is_multiple_of(10) {
            // Placeholder-only destinations must survive a conditional
            // write. Never ask the system to download the test file.
            let marker = folder.join(".target-試験.icloud");
            fs::write(&marker, b"synthetic").unwrap();
            assert_eq!(store(source.as_ptr(), cloud.as_ptr(), &id), 0);
            assert!(!destination.exists());
            fs::remove_file(marker).unwrap();
        }
        assert_eq!(store(source.as_ptr(), cloud.as_ptr(), &id), 1);
        assert_eq!(store(source.as_ptr(), cloud.as_ptr(), &id), 0);
        assert_eq!(fetch(cloud.as_ptr(), copy.as_ptr(), &mut id), 1);
        let st = destination.metadata().unwrap();
        assert_eq!(id.present, 1);
        assert_eq!(id.dev, st.st_dev() as u64);
        assert_eq!(id.ino, st.st_ino());
        assert_eq!(id.size, st.st_size() as i64);
        assert_eq!(
            (id.mtime_sec, id.mtime_nsec),
            (st.st_mtime(), st.st_mtime_nsec())
        );
        assert_eq!(fs::read_to_string(&output).unwrap(), data);
        fs::write(&input, b"updated").unwrap();
        if i.is_multiple_of(3) {
            // A competing save replaced the observed file before publication.
            fs::write(&output, b"competing").unwrap();
            fs::rename(&output, &destination).unwrap();
            assert_eq!(store(source.as_ptr(), cloud.as_ptr(), &id), 0);
            assert_eq!(fs::read(&destination).unwrap(), b"competing");
            assert_eq!(fetch(cloud.as_ptr(), copy.as_ptr(), &mut id), 1);
        }
        assert_eq!(store(source.as_ptr(), cloud.as_ptr(), &id), 1);
        assert_eq!(fetch(cloud.as_ptr(), copy.as_ptr(), ptr::null_mut()), 1);
        assert_eq!(fs::read(&output).unwrap(), b"updated");
        fs::remove_file(&input).unwrap();
        assert_eq!(store(source.as_ptr(), cloud.as_ptr(), &id), -1);
        assert_eq!(*__error(), 2);
        assert_eq!(fs::read(&destination).unwrap(), b"updated");
        let missing = name(&folder.join("missing/target"));
        assert_eq!(fetch(cloud.as_ptr(), missing.as_ptr(), &mut id), -1);
        assert_eq!(*__error(), 2);
        assert_eq!(id.present, 0);
        native::front_save_backup_exclude(cloud.as_ptr());
        ref_front_save_backup_exclude(cloud.as_ptr());
    }
}

fn simultaneous(root: &Path) {
    let dest = root.join("simultaneous");
    let cloud = name(&dest);
    let left = root.join("left");
    let right = root.join("right");
    fs::write(&left, b"left").unwrap();
    fs::write(&right, b"right").unwrap();
    let gate = Barrier::new(2);
    let store = |path: &Path| {
        let source = name(path);
        gate.wait();
        unsafe {
            native::front_save_sync_store(source.as_ptr(), cloud.as_ptr(), &CloudId::default())
        }
    };
    std::thread::scope(|scope| {
        let a = scope.spawn(|| store(&left));
        let b = store(&right);
        let a = a.join().unwrap();
        assert!(matches!((a, b), (1, 0) | (0, 1)));
        assert_eq!(
            fs::read(&dest).unwrap(),
            fs::read(if a == 1 { &left } else { &right }).unwrap()
        );
    });
}

fn main() {
    unsafe {
        alarm(120);
    }
    let root = PathBuf::from(env::args_os().nth(1).unwrap());
    for i in 0..200 {
        exercise(&root, i, true);
        exercise(&root, i, false);
    }
    simultaneous(&root);
    println!(
        "Save coordination: 200 paired local fetch/store, stale identity, error and concurrent publish checks passed"
    );
}
