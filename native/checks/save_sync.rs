// SPDX-License-Identifier: MIT
//! Synthetic save_sync.h comparisons. Each process uses its own local stores.
use std::env;
use std::ffi::{CStr, CString};
use std::fs::{self, File, FileTimes};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, symlink};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::SeqCst;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

#[path = "save_sync_abi.rs"]
mod save_location;
use save_location::*;

#[cfg(not(save_reference))]
#[path = "../save_sync.rs"]
mod save_sync;

unsafe extern "C" {
    fn setxattr(
        path: Text,
        name: Text,
        data: *const std::ffi::c_void,
        size: usize,
        position: u32,
        options: i32,
    ) -> i32;
    fn flock(fd: i32, mode: i32) -> i32;
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn _exit(status: i32) -> !;
    fn alarm(seconds: u32) -> u32;
}

fn directory(path: &str) {
    fs::DirBuilder::new().mode(0o755).create(path).unwrap();
}

fn stamp(path: &str, seconds: u64) {
    let time = UNIX_EPOCH + Duration::from_secs(seconds);
    let times = FileTimes::new().set_accessed(time).set_modified(time);
    File::open(path).unwrap().set_times(times).unwrap();
}

fn put(path: &str, data: &[u8], seconds: u64) {
    fs::write(path, data).unwrap();
    stamp(path, seconds);
}

fn file(path: &str, data: &str) {
    put(path, data.as_bytes(), 1010);
}

fn expect(path: &str, data: &str) {
    assert_eq!(fs::read(path).unwrap(), data.as_bytes(), "{path}");
}

fn absent(path: &str) {
    assert!(!Path::new(path).try_exists().unwrap(), "{path}");
}

fn count_side(side: &str) -> usize {
    let entries = match fs::read_dir("save-backups") {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return 0,
        Err(err) => panic!("{err}"),
    };
    entries
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name().into_string().unwrap();
            assert!(!name.contains("-stage."));
            name.contains(side)
        })
        .count()
}

fn stop() {
    dm_save_sync_stop();
    save_store_release_all();
    assert_eq!(save_sync_choice_used(), 0);
    assert_ne!(save_sync_flush(50), 0);
}

fn locks() {
    const OWNER: Text = c"owner".as_ptr();
    const EXCLUSIVE_NONBLOCK: i32 = 2 | 4;
    let (mut a, mut b) = (0, 0);
    assert_eq!(unsafe { save_store_acquire_temp(OWNER, &mut a) }, 0);
    assert_ne!(a, 0);
    assert_eq!(
        unsafe { save_store_acquire_temp(c"./owner///".as_ptr(), &mut b) },
        0
    );
    assert_eq!(b, a);
    let lock = File::options()
        .read(true)
        .write(true)
        .open("owner.lock")
        .unwrap();
    let try_lock = || unsafe { flock(lock.as_raw_fd(), EXCLUSIVE_NONBLOCK) };
    let busy = || {
        assert_ne!(try_lock(), 0);
        assert_eq!(errno(), EAGAIN);
    };
    busy();
    save_store_release(a);
    busy();
    assert_eq!(unsafe { save_store_acquire(OWNER) }, 0);
    save_store_release(b);
    busy();
    // Run before starting any workers, and return from the child via _exit.
    let pid = unsafe { fork() };
    assert!(pid >= 0);
    if pid == 0 {
        unsafe { _exit(i32::from(save_store_acquire(OWNER) != LOCK_BUSY)) }
    }
    let mut status = 0;
    assert_eq!(unsafe { waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, 0);
    save_store_release_all();
    assert_eq!(try_lock(), 0);
    assert_eq!(unsafe { save_sync_mount(OWNER, TITLE) }, LOCK_BUSY);
    drop(lock);
    assert_eq!(unsafe { save_sync_mount(OWNER, TITLE) }, 0);
    stop();
    symlink("owner.lock", "link.lock").unwrap();
    assert_eq!(
        unsafe { save_store_acquire_temp(c"link".as_ptr(), &mut b) },
        LOCK_ERR
    );
    assert_eq!(b, 0);
    assert_eq!(unsafe { save_store_acquire_temp(null(), &mut a) }, LOCK_ERR);
    assert_eq!(a, 0);
    assert_eq!(
        unsafe { save_store_acquire_temp(OWNER, null_mut()) },
        LOCK_ERR
    );
    assert_eq!(
        unsafe { save_sync_mount_user(OWNER, TITLE, 8, 0) },
        LOCK_ERR
    );
    save_sync_committed_user(-1);
    save_sync_committed_user(8);
}

fn guest_name(path: &CStr, data: &[u8]) {
    const XATTR_NOFOLLOW: i32 = 1;
    let result = unsafe {
        setxattr(
            path.as_ptr(),
            c"org.d2rmobile.guest-name".as_ptr(),
            data.as_ptr().cast(),
            data.len(),
            0,
            XATTR_NOFOLLOW,
        )
    };
    assert_eq!(result, 0);
}

fn archive_trial(i: usize) {
    const ORIGINAL: Text = c"original".as_ptr();
    const PACKED: Text = c"packed".as_ptr();
    const SNAP: Text = c"snap".as_ptr();
    let data: Vec<_> = (0..131075).map(|j| (i * 79 + j * 13) as u8).collect();
    let lengths = [0, 1, 2, 63, 32767, 65535, 65536, 65537, 131075];
    let len = lengths[i % lengths.len()];
    directory("original");
    directory("original/dir");
    file("original/.DS_Store", "skip");
    symlink("dir", "original/link").unwrap();
    put("original/dir/record", &data[..len], 11000 + i as u64);
    if i % 2 == 1 {
        guest_name(c"original/dir/record", &data[..=i]);
        guest_name(c"original/dir", b"Dir");
    }
    stamp("original/dir", 12000 + i as u64);
    let device = !i.is_multiple_of(3);
    if device {
        directory("original_device");
        put("original_device/A", &data[..i], 9000 + i as u64);
    }
    let sizes = [
        " +0050\t -0 ",
        "100 8\n",
        "1 -3",
        "0 0",
        "2 1 1",
        "bad",
        "9223372036854775808 1",
        "1\x0b23",
        "1 9223372036854775807\r\n",
    ];
    file("original.size", sizes[i % sizes.len()]);
    if !i.is_multiple_of(4) {
        file("original_device.size", "111 222");
    }
    let (mut pre, mut meta, mut copy) = (Meta::new(), Meta::new(), Meta::new());
    assert_eq!(unsafe { ss_scan(ORIGINAL, &mut pre) }, 0);
    assert_eq!(unsafe { ss_pack(ORIGINAL, TITLE, PACKED, &mut meta) }, 0);
    assert_eq!(pre.hash(), meta.hash());
    assert_eq!(text(&meta.title), "A1B2");
    assert_eq!(unsafe { ss_read(PACKED, c"out".as_ptr(), &mut copy) }, 0);
    assert_eq!(copy.hash(), pre.hash());
    assert_eq!(unsafe { ss_scan(c"out/save".as_ptr(), &mut copy) }, 0);
    assert_eq!(copy.hash(), meta.hash());
    assert_eq!(meta.saved, 11000 + i as i64);
    assert_eq!(meta.files, 1 + i32::from(device));
    assert_eq!(
        unsafe { ss_read(PACKED, c"out".as_ptr(), &mut copy) },
        READ_UNAVAILABLE
    );
    assert_eq!(unsafe { ss_snapshot_committed_unlocked(ORIGINAL, SNAP) }, 0);
    assert_eq!(unsafe { ss_scan(SNAP, &mut copy) }, 0);
    assert_eq!(copy.hash(), meta.hash());
    set_errno(ERANGE);
    unsafe { ss_discard_snapshot(SNAP) };
    assert_eq!(errno(), ERANGE);
    absent("snap");
    absent("snap.size");
    let mut packed = fs::read("packed").unwrap();
    let n = packed.len();
    assert!((1..140000).contains(&n));
    let checksum = packed.iter().fold(0u32, |sum, b| {
        sum.wrapping_mul(31).wrapping_add(u32::from(*b))
    });
    println!(
        "packed {i} {n} {checksum:08x} {} {} {}",
        meta.hash(),
        meta.files,
        meta.bytes
    );
    match i % 7 {
        0 => packed[8] = 2,
        1 => packed.truncate(i * 73 % n),
        2 => packed.push(1),
        3 => packed[144] = 4,
        4 => packed[16] ^= 1,
        5 => packed[168..176].copy_from_slice(b"save/../"),
        _ => packed[148..150].fill(255),
    }
    put("invalid", &packed, 100);
    let expected = if i.is_multiple_of(7) {
        READ_UNAVAILABLE
    } else {
        READ_MALFORMED
    };
    assert_eq!(
        unsafe { ss_read(c"invalid".as_ptr(), null(), &mut copy) },
        expected
    );
    assert_eq!((copy.files, copy.hash[0], copy.bytes), (0, 0, 0));
    assert_eq!(
        unsafe { ss_read(c"absent".as_ptr(), null(), &mut copy) },
        READ_UNAVAILABLE
    );
    assert_eq!(errno(), ENOENT);
    let h = [c"", c"A", c"B", c"C"].map(CStr::as_ptr);
    for ask in 0..2 {
        let mut both = 0;
        let way = unsafe {
            ss_decide(
                h[i % 4],
                h[(i >> 2) % 4],
                h[(i >> 4) % 4],
                (i % 3) as i64,
                ((i >> 2) % 3) as i64,
                ask,
                &mut both,
            )
        };
        println!("decision {way} {both}");
    }
}

fn lifecycle(i: i32) {
    let user = (i / 14) % 8;
    let mode = i % 14;
    let cloud = if user == 0 {
        "cloud%root/A1B2/save.dmsync".to_owned()
    } else {
        format!("cloud%root/A1B2/save_user{}.dmsync", user + 1)
    };
    let path = CString::new(cloud.as_str()).unwrap();
    directory("cloud%root");
    directory("cloud%root/A1B2");
    directory("save");
    directory("remote");
    if mode != 1 {
        put("save/data", b"mine", 4000 + i as u64);
        file("save.size", "230 4\n");
    }
    directory("save_device");
    if mode != 1 || user != 0 {
        file("save_device/d", "device");
    }
    put("remote/data", b"theirs", 5000 + i as u64);
    file("remote.size", "140 6\n");
    let (mut remote, mut after) = (Meta::new(), Meta::new());
    if mode == 11 && user != 0 {
        fs::remove_file("save_device/d").unwrap();
    }
    let source = if mode == 11 { SAVE } else { c"remote".as_ptr() };
    let title = if mode == 8 { c"abcd".as_ptr() } else { TITLE };
    assert_eq!(
        unsafe { ss_pack(source, title, path.as_ptr(), &mut remote) },
        0
    );
    if mode == 11 && user != 0 {
        file("save_device/d", "device");
    }
    match mode {
        0 | 13 => fs::remove_file(&cloud).unwrap(),
        6 | 12 => file(&cloud, "damaged"),
        7 => File::options()
            .read(true)
            .write(true)
            .open(&cloud)
            .unwrap()
            .write_all_at(&[2], 8)
            .unwrap(),
        _ => {}
    }

    let folder = if i % 2 == 1 {
        "cloud%root///"
    } else {
        "cloud%root/A1B2"
    };
    let choice = match mode {
        2 => format!("cloud:{}", remote.hash()),
        3 | 10 => format!("local:{}", remote.hash()),
        5 => "offline".to_owned(),
        9 => "local:00000000000000000000000000000000".to_owned(),
        _ => "ask".to_owned(),
    };
    // Change the process environment only between trials, after stop() has
    // joined the previous sender and before starting any new transfers.
    unsafe {
        env::set_var("DM_SAVE_SYNC", folder);
        env::set_var("DM_SAVE_SYNC_CHOICE", choice);
    }
    let mut report = [0u8; 1024];
    let mut short = [0u8; 8];
    assert_eq!(
        unsafe {
            save_sync_report_user(
                c"save///".as_ptr(),
                TITLE,
                null(),
                user,
                5000,
                report.as_mut_ptr().cast(),
                report.len(),
            )
        },
        0
    );
    assert_eq!(
        unsafe {
            save_sync_report_user(
                SAVE,
                TITLE,
                c"".as_ptr(),
                user,
                5000,
                short.as_mut_ptr().cast(),
                short.len(),
            )
        },
        -1
    );
    assert_eq!(text(&short), "sync=0 ");
    println!("before {i} {}", text(&report));
    STALE.store(mode == 12, SeqCst);
    BAD_SNAPSHOT.store(mode == 13, SeqCst);
    for _ in 0..2 {
        assert_eq!(
            unsafe { save_sync_mount_user(SAVE, TITLE, user, i32::from(mode != 10)) },
            0
        );
    }
    let success = matches!(mode, 0..=3 | 6 | 10 | 11);
    assert_eq!(save_sync_flush(5000), i32::from(success));
    assert_eq!(
        save_sync_choice_used(),
        i32::from(matches!(mode, 2 | 3 | 9))
    );
    assert_eq!(
        unsafe {
            save_sync_report_user(
                SAVE,
                TITLE,
                c"cloud%root".as_ptr(),
                user,
                5000,
                report.as_mut_ptr().cast(),
                report.len(),
            )
        },
        0
    );
    println!(
        "after {i} {} {} {} {}",
        text(&report),
        count_side(" local"),
        count_side(" cloud"),
        count_side(" start")
    );
    if user != 0 {
        expect("save_device/d", "device");
    }
    if matches!(mode, 1 | 2 | 10) {
        expect("save/data", "theirs");
        expect("save.size", "140 6\n");
    }
    if success {
        assert_eq!(unsafe { ss_read(path.as_ptr(), null(), &mut after) }, 0);
        assert!(text(&report).contains(after.hash()));
        put("save/data", &i.to_ne_bytes(), 6000 + i as u64);
        save_sync_committed_user(user);
        assert_ne!(save_sync_flush(5000), 0);
        assert_eq!(unsafe { ss_read(path.as_ptr(), null(), &mut after) }, 0);
        assert_eq!(after.saved, 6000 + i64::from(i));
        println!("commit {i} {} {}", after.hash(), after.files);
    }
    stop();
    assert_eq!(
        unsafe { save_sync_after_exit_user(c"save///".as_ptr(), TITLE, user) },
        i32::from(success)
    );
    if mode == 12 {
        expect(&cloud, "damaged");
    }
    BAD_SNAPSHOT.store(false, SeqCst);
    STALE.store(false, SeqCst);
}

// The pinned parser accepts duplicate rows. Exercise the stricter Rust
// parser separately and share all of the valid recovery trials.
#[cfg(not(save_reference))]
fn malformed_journals(folder: &str, size: &str) {
    let rows = [
        "",
        "kept\tsave-backups/old\n",
        folder,
        "folder\t1\t1\t0\t0\n",
        size,
        "size\t1\t0\t0\t0\n",
    ];
    // Row zero inserts an extra line. Other indices replace an existing row.
    let bad = [
        (0, "kept\t\n"),
        (0, "folder\t0\t0\t0\t0\n"),
        (0, rows[3]),
        (0, "size\t0\t0\t0\t0\n"),
        (0, rows[5]),
        (0, "unknown\t0\n"),
        (2, "folder\t0\t2\t1\n"),
        (3, "folder\t1\t1\t0\t0\textra\n"),
        (3, "folder\t1\t0\t17\t21\n"),
        (3, "folder\t1\t1\t17\t21\n"),
        (4, "size\t0\t0\t17\t21\n"),
        (5, "size\t1\t0\t0\t0\textra\n"),
        (5, "size\t1\t2\t1\t1\n"),
        (5, ""),
    ];
    let mut trials = 0;
    for user in 0..8 {
        for reverse in [false, true] {
            for (index, line) in bad {
                let mut lines = rows;
                lines[index] = line;
                if reverse {
                    lines.reverse();
                }
                let journal = lines.concat();
                assert!(journal.len() < 512);
                file("save.pull", &journal);
                assert_eq!(unsafe { save_sync_mount_user(SAVE, TITLE, user, 0) }, -1);
                expect("save.pull", &journal);
                expect("save/record", "incoming");
                expect("save.size", "123 4\n");
                expect("save_device/imported", "second");
                expect("save_device.size", "900 200");
                expect("save-backups/old/save/record", "prior");
                expect("save-backups/old/save.size", "234 4\n");
                stop();
                trials += 1;
            }
        }
    }
    assert_eq!(trials, 224);
}

fn check_report(wait: i32, expected: &str) {
    let mut report = [0u8; 1024];
    assert_eq!(
        unsafe {
            save_sync_report(
                SAVE,
                TITLE,
                null(),
                wait,
                report.as_mut_ptr().cast(),
                report.len(),
            )
        },
        0
    );
    assert!(text(&report).contains(expected));
}

fn recovery() {
    directory("recovery");
    env::set_current_dir("recovery").unwrap();
    // Locks and replacement tests have finished. No worker is active.
    unsafe { env::set_var("DM_SAVE_SYNC", "0") };
    directory("save-backups");
    directory("save-backups/old");
    directory("save-backups/old/save");
    file("save-backups/old/save/record", "prior");
    file("save-backups/old/save.size", "234 4\n");
    directory("save");
    file("save/record", "incoming");
    file("save.size", "123 4\n");
    directory("save_device");
    file("save_device/imported", "second");
    file("save_device.size", "900 200");
    let d = fs::metadata("save-backups/old/save").unwrap();
    let cap = fs::metadata("save-backups/old/save.size").unwrap();
    let folder = format!("folder\t0\t2\t{}\t{}\n", d.dev(), d.ino());
    let size = format!("size\t0\t1\t{}\t{}\n", cap.dev(), cap.ino());
    #[cfg(not(save_reference))]
    malformed_journals(&folder, &size);
    file(
        "save.pull",
        &format!("kept\tsave-backups/old\n{folder}folder\t1\t1\t0\t0\n{size}size\t1\t0\t0\t0\n"),
    );
    check_report(1, "pull=1");
    assert_eq!(unsafe { save_sync_after_exit(SAVE, TITLE) }, 0);
    assert_eq!(unsafe { save_sync_mount(SAVE, TITLE) }, 0);
    expect("save/record", "prior");
    expect("save.size", "234 4\n");
    absent("save.pull");
    absent("save_device.size");
    assert!(Path::new("save_device").exists());
    absent("save_device/imported");
    stop();
    // A legacy journal omits both size rows. Leave capacity records alone.
    file(
        "save.pull",
        &format!("# legacy\nkept\t\n{folder}folder\t1\t1\t0\t0\n"),
    );
    assert_eq!(unsafe { save_sync_mount(SAVE, TITLE) }, 0);
    absent("save.pull");
    expect("save/record", "prior");
    expect("save.size", "234 4\n");
    stop();
    file(
        "save.pull",
        "kept\tmissing\nfolder\t0\t2\t1\t1\nfolder\t1\t1\t0\t0\n",
    );
    assert_eq!(unsafe { save_sync_mount(SAVE, TITLE) }, -1);
    fs::remove_file("save.pull").unwrap();
    assert_eq!(unsafe { save_sync_mount(SAVE, TITLE) }, -1);
    stop();
    file("save.pull", "interrupted");
    assert_eq!(unsafe { save_sync_mount(SAVE, TITLE) }, -1);
    stop();
    fs::remove_file("save.pull").unwrap();
    directory("save-backups/.start-stage.dead");
    directory("save-backups/retain this");
    for i in 0i32..14 {
        put("save/record", &i.to_ne_bytes(), 15000);
        assert_eq!(unsafe { save_sync_mount(SAVE, TITLE) }, 0);
        stop();
    }
    assert_eq!(unsafe { save_sync_mount(SAVE, TITLE) }, 0);
    stop();
    assert_eq!(count_side(" start"), 10);
    assert!(Path::new("save-backups/retain this").exists());
    env::set_current_dir("..").unwrap();
}

fn replace(source: &CStr) -> i32 {
    unsafe { ss_store_conditional(source.as_ptr(), c"dest".as_ptr(), &CloudId::default()) }
}

fn simultaneous() {
    file("left", "left");
    file("right", "right");
    let left = thread::spawn(|| replace(c"left"));
    let right = replace(c"right");
    assert_eq!(left.join().unwrap(), 1 - right);
    expect("dest", if right != 0 { "right" } else { "left" });
    let mut id = CloudId::default();
    assert_eq!(
        unsafe { ss_fetch_copy(c"dest".as_ptr(), c"copy".as_ptr(), &mut id) },
        1
    );
    fs::rename("left", "dest").unwrap();
    assert_eq!(
        unsafe { ss_store_conditional(c"right".as_ptr(), c"dest".as_ptr(), &id) },
        STORE_STALE
    );
    expect("dest", "left");
    file(".missing.icloud", "pending");
    assert_eq!(
        unsafe { ss_fetch_copy(c"missing".as_ptr(), c"copy".as_ptr(), &mut id) },
        -1
    );
    assert_eq!(errno(), EAGAIN);
    assert_eq!(id.present, 0);
    assert_eq!(
        unsafe { ss_store_conditional(c"right".as_ptr(), c"missing".as_ptr(), &id) },
        STORE_STALE
    );
    absent("missing");
}

fn pending_upload() {
    directory("pending");
    env::set_current_dir("pending").unwrap();
    directory("save");
    file("save/a", "one");
    // The recovery mounts have all been stopped before this trial.
    unsafe {
        env::set_var("DM_SAVE_SYNC", "sync");
        env::set_var("DM_SAVE_SYNC_CHOICE", "ask");
    }
    HOLD.store(true, SeqCst);
    assert_eq!(unsafe { save_sync_mount(SAVE, TITLE) }, 0);
    while !PAUSED.load(SeqCst) {
        thread::sleep(Duration::from_millis(1));
    }
    file("save/a", "second");
    save_sync_committed();
    assert_eq!(save_sync_flush(1), 0);
    HOLD.store(false, SeqCst);
    assert_ne!(save_sync_flush(5000), 0);
    stop();
    SLOW.store(true, SeqCst);
    check_report(1, "cloud=-1");
    check_report(1000, "cloud=1");
    while !LATE.load(SeqCst) {
        thread::sleep(Duration::from_millis(1));
    }
    let (mut local, mut cloud) = (Meta::new(), Meta::new());
    assert_eq!(unsafe { ss_scan(SAVE, &mut local) }, 0);
    assert_eq!(
        unsafe { ss_read(c"sync/A1B2/save.dmsync".as_ptr(), null(), &mut cloud) },
        0
    );
    assert_eq!(local.hash(), cloud.hash());
    assert_eq!(local.bytes, 6);
    env::set_current_dir("..").unwrap();
}

fn main() {
    unsafe { alarm(180) };
    let mut args = env::args_os().skip(1);
    let root = args.next().unwrap();
    check_layouts(&fs::read_to_string(args.next().unwrap()).unwrap());
    env::set_current_dir(root).unwrap();
    locks();
    simultaneous();
    recovery();
    pending_upload();
    for i in 0..224 {
        let dir = format!("trial-{i}");
        directory(&dir);
        env::set_current_dir(dir).unwrap();
        archive_trial(i);
        lifecycle(i as i32);
        env::set_current_dir("..").unwrap();
    }
}
