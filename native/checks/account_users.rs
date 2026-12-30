//! Run once for each implementation in a separate, empty temporary directory.
//! All environment changes precede thread creation or follow all joins.
use std::{
    env,
    ffi::{CString, c_char, c_void},
    fs,
    io::{Read, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    ptr,
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn dm_account_users() -> u32;
    fn dm_account_users_reload() -> u32;
    fn dm_account_users_teardown();
    fn dm_account_user(uid: *const c_void) -> i32;
    fn dm_account_create_user(user: i32) -> i32;
    fn dm_account_add_user(nick: *const c_char) -> i32;
    fn dm_account_set_nickname(user: i32, nick: *const c_char) -> i32;
    fn dm_account_nick_valid(nick: *const c_char) -> i32;
    fn dm_account_nickname(user: i32, out: *mut c_char, cap: usize);
    fn dm_account_custom_nickname(user: i32, out: *mut c_char, cap: usize) -> i32;
    fn dm_account_parse_user_env(value: *const c_char) -> i32;
    fn dm_account_preselected_user() -> i32;
    fn dm_account_save_dir(out: *mut c_char, cap: usize, save: *const c_char, user: i32) -> i32;
}

fn directory(name: &str) -> PathBuf {
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    assert_eq!(home, Path::new(&env::var_os("TMPDIR").unwrap()));
    let private = home.join(name);
    fs::create_dir(&private).unwrap();
    private
}

fn trial_inputs() {
    let mut seed = 0x51e6_0132u32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as u8
    };
    unsafe {
        assert_eq!(dm_account_nick_valid(ptr::null()), 0);
        assert_eq!(dm_account_parse_user_env(ptr::null()), -1);
        assert_eq!(dm_account_user(ptr::null()), -1);
        assert_eq!(
            dm_account_save_dir(ptr::null_mut(), 42, c"save".as_ptr(), 1),
            -1
        );
    }
    for n in 0..4096 {
        let mut name: Vec<u8> = (0..n % 41)
            .map(|_| {
                let b = next();
                if n % 2 == 0 { b % 95 + 32 } else { b.max(1) }
            })
            .collect();
        if n % 16 == 0 {
            name = format!("{}", n / 16).into_bytes();
        }
        let nick = CString::new(name).unwrap();
        let p = (n / 8) % 11 - 1;
        let cap = n as usize % 40;
        let mut out = [0x55u8; 42];
        let save = [
            c"",
            c"/",
            c"////",
            c"save///",
            c"/path with spaces///",
            c"\xff/",
        ][n as usize % 6];
        unsafe {
            let rc = dm_account_save_dir(out.as_mut_ptr().add(1).cast(), cap, save.as_ptr(), p);
            assert_eq!(out[0], 0x55);
            assert_eq!(out[cap + 1], 0x55);
            println!(
                "{} {} {rc} {out:?}",
                dm_account_nick_valid(nick.as_ptr()),
                dm_account_parse_user_env(nick.as_ptr())
            );
        }
    }
}

fn snapshot(path: &Path) {
    unsafe {
        let mask = dm_account_users();
        println!(
            "mask {mask} preselected {} file {:?}",
            dm_account_preselected_user(),
            fs::read(path).ok()
        );
        for p in -1i32..=8 {
            let mut uid = [0u8; 17];
            uid[1..9].copy_from_slice(
                &(0x7862_6c00_0000_0001u64.wrapping_add_signed(p as i64)).to_ne_bytes(),
            );
            uid[9..].copy_from_slice(&0x5357_4e41_5449_5645u64.to_ne_bytes());
            let id = dm_account_user(uid.as_ptr().add(1).cast());
            let expected = if (0..8).contains(&p) && mask & (1 << p) != 0 {
                p
            } else {
                -1
            };
            assert_eq!(id, expected);
            uid[16] ^= 1;
            assert_eq!(dm_account_user(uid.as_ptr().add(1).cast()), -1);
            let cap = ((p + 1) as usize * 13 + mask as usize) % 38;
            let mut out = [0x55u8; 40];
            dm_account_nickname(p, out.as_mut_ptr().add(1).cast(), cap);
            assert_eq!(out[0], 0x55);
            assert_eq!(out[cap + 1], 0x55);
            let mut raw = [0x55u8; 40];
            let custom = dm_account_custom_nickname(p, raw.as_mut_ptr().add(1).cast(), cap);
            assert_eq!(custom, dm_account_custom_nickname(p, ptr::null_mut(), 3));
            assert_eq!(raw[0], 0x55);
            assert_eq!(raw[cap + 1], 0x55);
            println!("{id} {custom} {out:?} {raw:?}");
        }
    }
}

fn parity() {
    let dir = directory("fixtures");
    let save = dir.join("save");
    let path = dir.join("save.users");
    trial_inputs();
    unsafe {
        assert_eq!(dm_account_users(), 1);
        assert_eq!(dm_account_add_user(ptr::null()), -1);
        env::set_var("DM_SAVE", "s".repeat(1018));
        assert_eq!(dm_account_users(), 0);
        env::set_var("DM_SAVE", dir.join("missing/save"));
        assert_eq!(dm_account_create_user(1), -1);
        assert_eq!(dm_account_users(), 1);
        env::set_var("DM_SAVE", save.join(""));
    }
    for n in 0..256 {
        let mask = (n as u32 * 73) & 255 | 1;
        let original = match n % 5 {
            0 => format!("nxnative-users-1 {mask:02x}\n"),
            1 => format!("nxnative-users-2\t{mask:#X}\r\nname 1 Zoë {n}\r\n"),
            2 => format!("nxnative-users-1{mask:x}"),
            3 => format!("nxnative-users-2 +{mask:x} \t\nname 1 🦀"),
            _ => format!("nxnative-users-2 {mask:02x}\nname 1 玩家一\n"),
        };
        fs::write(&path, original).unwrap();
        unsafe {
            env::set_var("DM_USER", (n % 11).to_string());
            env::set_var("DM_NICK", if n % 3 == 0 { "Override" } else { "" });
            assert_eq!(dm_account_users_reload(), mask);
            snapshot(&path);
            let slot = n % 10 - 1;
            let custom = CString::new(format!("fixture {n} 🦀")).unwrap();
            let nick = match n % 4 {
                0 => ptr::null(),
                1 => c"".as_ptr(),
                2 => custom.as_ptr(),
                _ => c" leading".as_ptr(),
            };
            println!("create {}", dm_account_create_user(slot));
            println!("set {}", dm_account_set_nickname((n / 3) % 9, nick));
            println!("add {}", dm_account_add_user(nick));
            println!("rename {}", dm_account_set_nickname(0, custom.as_ptr()));
            dm_account_users_teardown();
            snapshot(&path);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let mask = dm_account_users();
            let invalid = match n % 12 {
                0 => vec![],
                1 => format!("nxnative-users-2 {:02x}\n", n * 2).into_bytes(),
                2 => format!("nxnative-users-2 01\nname 2 ghost{n}\n").into_bytes(),
                3 => format!("nxnative-users-2 01\nname 1 X\nname 1 Y{n}").into_bytes(),
                4 => format!("nxnative-users-1 01\nname 1 v{n}").into_bytes(),
                5 => b"nxnative-users-2 01\nname 1 \xed\xa0\x80".to_vec(),
                6 => vec![b'1'; 2048 + n as usize],
                7 => format!(
                    "nxnative-users-2 01\nname 1 {}\n",
                    "x".repeat(33 + n as usize)
                )
                .into_bytes(),
                8 => b"nxnative-users-1 01\0".to_vec(),
                9 => b"nxnative-users-1 01\n\n".to_vec(),
                10 => format!("nxnative-users-2 01\nname 1 * {n} ").into_bytes(),
                _ => format!("nxnative-users-2 {:x}\n", 0x101 + n).into_bytes(),
            };
            fs::write(&path, &invalid).unwrap();
            assert_eq!(dm_account_users(), mask);
            assert_eq!(dm_account_users_reload(), 0);
            assert_eq!(dm_account_create_user(1), -1);
            assert_eq!(dm_account_add_user(c"new".as_ptr()), -1);
            assert_eq!(dm_account_set_nickname(0, c"bad".as_ptr()), -1);
            assert_eq!(fs::read(&path).unwrap(), invalid);
            fs::remove_file(&path).unwrap();
            dm_account_users_teardown();
            assert_eq!(dm_account_users(), 1);
        }
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

// The old force-reload path could let concurrent registrations pick the
// same slot. Assert the stronger read-modify-write contract separately.
fn stress() {
    let dir = directory("stress");
    let path = dir.join("save.users");
    unsafe {
        env::set_var("DM_SAVE", dir.join("save"));
    }
    let target = dir.join("other");
    fs::write(&target, b"nxnative-users-1 03\n").unwrap();
    symlink(&target, &path).unwrap();
    unsafe {
        assert_eq!(dm_account_users_reload(), 0);
        assert_eq!(dm_account_create_user(2), -1);
    }
    assert!(path.is_symlink());
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    unsafe {
        assert_eq!(dm_account_users_reload(), 0);
    }
    fs::remove_dir(&path).unwrap();
    unsafe {
        assert_eq!(dm_account_users_reload(), 1);
    }
    fs::write(&path, b"broken").unwrap();
    unsafe {
        assert_eq!(dm_account_create_user(1), -1);
    }
    assert_eq!(fs::read(&path).unwrap(), b"broken");
    for mask in ["100000001", "-ffffffff"] {
        let invalid = format!("nxnative-users-1 {mask}\n");
        fs::write(&path, &invalid).unwrap();
        unsafe {
            assert_eq!(dm_account_users_reload(), 0);
            assert_eq!(dm_account_create_user(1), -1);
        }
        assert_eq!(fs::read(&path).unwrap(), invalid.as_bytes());
    }
    fs::remove_file(&path).unwrap();

    for _ in 0..32 {
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let mut handles = vec![];
            for worker in 0..8 {
                let barrier = &barrier;
                handles.push(scope.spawn(move || {
                    let nick = CString::new(format!("worker {worker}")).unwrap();
                    barrier.wait();
                    let slot = unsafe { dm_account_add_user(nick.as_ptr()) };
                    (slot, nick)
                }));
            }
            let mut registered = handles
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<Vec<_>>();
            registered.sort();
            assert_eq!(
                registered.iter().map(|(slot, _)| *slot).collect::<Vec<_>>(),
                [-1, 1, 2, 3, 4, 5, 6, 7]
            );
            assert_eq!(unsafe { dm_account_users_reload() }, 255);
            for (slot, nick) in registered.into_iter().skip(1) {
                let mut actual = [0u8; 33];
                unsafe {
                    dm_account_nickname(slot, actual.as_mut_ptr().cast(), actual.len());
                }
                assert_eq!(actual.split(|b| *b == 0).next().unwrap(), nick.as_bytes());
            }
        });
        fs::remove_file(&path).unwrap();
    }
    assert_eq!(fs::read(&target).unwrap(), b"nxnative-users-1 03\n");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    println!("256 concurrent registrations, symlink rejection and stale-file protection passed");
}

// Exercise the same store across independent address spaces. Synchronize
// through pipes so no coordination files appear in the directory under test.
fn worker(id: i32) {
    assert!((0..8).contains(&id));
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    assert_eq!(home, Path::new(&env::var_os("TMPDIR").unwrap()));
    assert_eq!(
        fs::canonicalize(&home).unwrap(),
        env::current_dir().unwrap()
    );
    let name = CString::new(format!("writer {id}")).unwrap();
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut op = [0u8; 1];
    while input.read_exact(&mut op).is_ok() {
        let rc = match op[0] {
            b'a' => unsafe { dm_account_add_user(name.as_ptr()) },
            b'c' => unsafe { dm_account_create_user(1) },
            b's' => unsafe { dm_account_set_nickname(id, name.as_ptr()) },
            b'h' => {
                let lock = fs::File::open(".").unwrap();
                lock.try_lock().unwrap();
                output.write_all(&[1]).unwrap();
                output.flush().unwrap();
                input.read_exact(&mut op).unwrap();
                // Leave the descriptor open to check OS-level lock recovery.
                std::process::exit(0);
            }
            _ => panic!("unexpected fixture command"),
        };
        output.write_all(&[(rc + 1) as u8]).unwrap();
        output.flush().unwrap();
    }
}

struct Writer {
    child: Child,
    replies: Receiver<u8>,
}

impl Writer {
    fn start(id: usize, dir: &Path) -> Self {
        // Relative and absolute spellings must contend for the same lock.
        let save = if id.is_multiple_of(2) {
            dir.join("save")
        } else {
            PathBuf::from("save/")
        };
        let mut child = Command::new(env::current_exe().unwrap())
            .arg("worker")
            .arg(id.to_string())
            .env_clear()
            .current_dir(dir)
            .env("HOME", dir)
            .env("TMPDIR", dir)
            .env("CFFIXED_USER_HOME", dir)
            .env("DM_SAVE", save)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = child.stdout.take().unwrap();
        let (send, replies) = channel();
        std::thread::spawn(move || {
            let mut byte = [0];
            while output.read_exact(&mut byte).is_ok() {
                if send.send(byte[0]).is_err() {
                    break;
                }
            }
        });
        Self { child, replies }
    }
    fn request(&mut self, op: u8) {
        self.child.stdin.as_mut().unwrap().write_all(&[op]).unwrap();
    }
    fn reply(&self) -> i32 {
        i32::from(self.replies.recv_timeout(Duration::from_secs(5)).unwrap()) - 1
    }
    fn finish(mut self) {
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success());
    }
}

fn process_stress() {
    let dir = directory("processes");
    let file = dir.join("save.users");
    let mut workers: [Writer; 8] = std::array::from_fn(|id| Writer::start(id, &dir));
    let batch = |workers: &mut [Writer; 8], op| {
        for w in workers.iter_mut() {
            w.request(op);
        }
        workers.each_ref().map(Writer::reply)
    };
    for _ in 0..32 {
        let slots = batch(&mut workers, b'a');
        let mut sorted = slots;
        sorted.sort_unstable();
        assert_eq!(sorted, [-1, 1, 2, 3, 4, 5, 6, 7]);
        let mut expected = String::from("nxnative-users-2 ff\n");
        for slot in 1..8 {
            let id = slots.iter().position(|p| *p == slot).unwrap();
            expected.push_str(&format!("name {} writer {id}\n", slot + 1));
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), expected);
        assert_eq!(batch(&mut workers, b's'), [0; 8]);
        let mut expected = String::from("nxnative-users-2 ff\n");
        for id in 0..8 {
            expected.push_str(&format!("name {} writer {id}\n", id + 1));
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), expected);
        fs::remove_file(&file).unwrap();
        let mut results = batch(&mut workers, b'c');
        results.sort_unstable();
        assert_eq!(results, [-1, -1, -1, -1, -1, -1, -1, 0]);
        assert_eq!(fs::read_to_string(&file).unwrap(), "nxnative-users-1 03\n");
        fs::remove_file(&file).unwrap();
    }
    let original = "nxnative-users-1 01\n";
    fs::write(&file, original).unwrap();
    workers[7].request(b'h');
    assert_eq!(workers[7].reply(), 0);
    let start = Instant::now();
    for (id, op) in [b's', b'a', b'c'].into_iter().enumerate() {
        workers[id].request(op);
    }
    for worker in &workers[..3] {
        assert_eq!(worker.reply(), -1);
    }
    assert!(start.elapsed() >= Duration::from_millis(950));
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    workers[7].request(b'q');
    assert!(workers[7].child.wait().unwrap().success());
    workers[1].request(b'a');
    assert_eq!(workers[1].reply(), 1);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "nxnative-users-2 03\nname 2 writer 1\n"
    );
    for w in workers {
        w.finish();
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    println!(
        "8 processes x 32 registration, rename and fixed-slot races, timeout and recovery passed"
    );
}

fn main() {
    match env::args().nth(1).as_deref() {
        Some("worker") => worker(env::args().nth(2).unwrap().parse().unwrap()),
        Some("stress") => {
            stress();
            process_stress();
        }
        _ => parity(),
    }
}
