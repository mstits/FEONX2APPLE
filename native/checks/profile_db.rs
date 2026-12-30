//! Compare opaque binary records through the two real Mach-O dispatch tables.
//! All data comes from a deterministic generator inside the temporary fixture.
use std::{
    cell::Cell,
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    fs,
    io::{BufWriter, Write},
    path::Path,
    ptr::{null, null_mut},
    sync::{
        OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
};

type P = *mut u8;
type Text = *const c_char;
#[repr(C)]
struct Entry {
    name: Text,
    handler: *const c_void,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(h: *const u8, seg: Text, sec: Text, size: &mut usize) -> *const Entry;
    fn fixture_reload();
    fn dm_mii_default_charinfo(out: P);
    fn dm_mii_standin(dir: Text) -> i32;
}

fn services() -> HashMap<&'static str, *const c_void> {
    let mut result = HashMap::new();
    // Each process links this unit's registrations and no others.
    unsafe {
        let mut len = 0;
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut len,
        );
        assert!(p.is_aligned() && !p.is_null());
        assert_eq!(len, size_of::<[Entry; 18]>());
        let entries = std::slice::from_raw_parts(p, 18);
        for desc in include_str!(env!("FEO_PROFILE_NAMES")).lines() {
            let mut fields = desc.split('\t');
            let id = fields.next().unwrap();
            let name = fields.next().unwrap().as_bytes();
            let entry = entries
                .iter()
                .find(|e| CStr::from_ptr(e.name).to_bytes() == name)
                .unwrap();
            assert!(!entry.handler.is_null() && entry.alias.is_null());
            assert_eq!(
                CStr::from_ptr(entry.reason).to_str().unwrap(),
                fields.next().unwrap(),
                "{id}"
            );
            assert!(result.insert(id, entry.handler).is_none());
        }
    }
    assert_eq!(result.len(), 18);
    result
}

static ROOT: OnceLock<CString> = OnceLock::new();
static STACK: AtomicUsize = AtomicUsize::new(0);
thread_local! { static APPLET: Cell<bool> = const { Cell::new(false) }; }
static NEXT: AtomicU64 = AtomicU64::new(0x1234);
fn sp() -> usize {
    let addr: usize;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) addr, options(nostack, nomem)) };
    addr
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(STACK.load(Relaxed)) < 65536)
}
#[unsafe(no_mangle)]
extern "C" fn dm_system_dir(_: *mut c_char, _: usize) -> Text {
    ROOT.get().unwrap().as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_entropy64() -> u64 {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    NEXT.fetch_add(0x123456789, Relaxed)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_applet_enter(name: Text) {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    assert!(!APPLET.replace(true));
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"Mii editor");
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_leave() {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    assert!(APPLET.replace(false));
}

fn synthetic(seed: usize, records: usize) -> Vec<u8> {
    let mut data = vec![0; 0x1a98];
    data[..4].copy_from_slice(b"NFDB");
    let mut v = seed as u64 + 19;
    for b in &mut data[4..0x1a94] {
        v ^= v << 13;
        v ^= v >> 7;
        v ^= v << 17;
        *b = v as u8;
    }
    data[0x1a94] = if seed % 23 == 5 { 2 } else { 1 };
    data[0x1a95] = records as u8;
    let mut crc = 0u16;
    for &b in &data[..0x1a96] {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 15 == 1 { 0x1021 } else { 0 };
        }
    }
    data[0x1a96..].copy_from_slice(&crc.to_be_bytes());
    match seed % 23 {
        1 => data[5] ^= 1,
        2 => data[0] = b'?',
        3 => data.truncate(16),
        4 => data.push(0),
        _ => {}
    }
    data
}

fn main() {
    let path = std::env::args().nth(1).unwrap();
    std::env::set_current_dir(&path).unwrap();
    ROOT.set(
        CString::new(
            std::env::current_dir()
                .unwrap()
                .as_os_str()
                .as_encoded_bytes(),
        )
        .unwrap(),
    )
    .unwrap();
    let source = Path::new("save/8000000000000030/MiiDatabase.dat");
    let store = Path::new("host/MiiDatabase.dat");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::create_dir("host").unwrap();
    let handlers = services();
    macro_rules! service {
        ($label:literal, ($($ty:ty),*) $(-> $ret:ty)?) => {
            unsafe { std::mem::transmute::<*const c_void, unsafe extern "C" fn($($ty),*) $(-> $ret)?>(handlers[$label]) }
        };
    }
    let init = service!("Init", (P) -> u32);
    let fin = service!("Fin", (P));
    let avail = service!("Avail", (P) -> i32);
    let updated = service!("Updated", (P, i32) -> i32);
    let full = service!("Full", (P) -> i32);
    let count = service!("Count", (P, i32) -> i32);
    let get = service!("Get", (P,*mut i32,P,i32,i32) -> u32);
    let elements = service!("GetE", (P,*mut i32,P,i32,i32) -> u32);
    let index = service!("Index", (P,*mut i32,P) -> u32);
    let latest = service!("Latest", (P,P,i32) -> u32);
    let random = service!("Random", (P,P,*const i32) -> u32);
    let default = service!("Default", (P,P,i32) -> u32);
    let format = service!("Format", (P) -> u32);
    let import = service!("Import", (P,P,usize) -> u32);
    let export = service!("Export", (P,P,usize) -> u32);
    let append = service!("Append", (*mut i32) -> u32);
    let edit = service!("Edit", () -> u32);
    let edit_update = service!("EditUpdate", (P,P) -> u32);
    let output = std::io::stdout();
    let mut log = BufWriter::new(output.lock());
    let db = null_mut();
    let mut buf = vec![0xa5; 106 * 92 + 2];
    let mut info = [0u8; 88];
    let mut edited = [0u8; 88];
    let mut n = -1;
    // All guest outputs are backed by fully initialized storage. Deliberately
    // offset packed records by one byte and retain both surrounding canaries.
    unsafe {
        dm_mii_default_charinfo(info.as_mut_ptr());
        log.write_all(&info).unwrap();
        for i in 0..512 {
            STACK.store(if i < 256 { 0 } else { sp() }, Relaxed);
            let records = i % 102;
            let data = synthetic(i, records);
            fs::write(source, &data).unwrap();
            let mut existing = vec![i as u8; 8 + 88];
            existing[..8].copy_from_slice(b"DMMI\x01\x01\x00\x00");
            match i % 7 {
                0 => existing[4] = 2,
                1 => existing[5] = 101,
                2 => existing.truncate(12),
                3 => existing[0] = b'X',
                _ => {}
            }
            fs::write(store, &existing).unwrap();
            fixture_reload();
            assert_eq!(init(db), 0);
            assert_eq!(avail(db), 1);
            assert_eq!(format(db), 0);
            let before = count(db, 1);
            assert!((0..=100).contains(&before));
            assert_eq!(full(db), i32::from(before == 100));
            let src = (i % 8) as i32;
            let cap = (i % 111) as i32 - 3;
            for (call, size, flags, limit) in [(get, 88, src, cap), (elements, 92, 3, 106)] {
                buf.fill(0xa5);
                let dst = buf.as_mut_ptr().add(1);
                assert_eq!(call(db, &mut n, dst, limit, flags), 0);
                assert_eq!(n, count(db, flags).min(limit.max(0)));
                let end = 1 + n as usize * size;
                assert!(buf[end..].iter().all(|b| *b == 0xa5) && buf[0] == 0xa5);
                log.write_all(&n.to_le_bytes()).unwrap();
                log.write_all(&buf[..end]).unwrap();
            }
            let mut idx = -1;
            if before > 0 {
                info.copy_from_slice(&buf[1..89]);
                assert_eq!(index(db, &mut idx, info.as_mut_ptr()), 0);
                assert_eq!(idx, 0);
                info[45] ^= 1;
                assert_eq!(latest(db, info.as_mut_ptr(), 2), 0x87e);
                assert_eq!(latest(db, info.as_mut_ptr(), 1), 0);
                assert_eq!(&info, &buf[1..89]);
            }
            assert_eq!(index(db, &mut idx, null_mut()), 0x87e);
            assert_eq!(idx, -1);
            assert_eq!(get(db, &mut n, null_mut(), 16, 3), 0);
            assert_eq!(n, 0);
            assert_eq!(default(db, info.as_mut_ptr(), (i % 12) as i32 - 3), 0);
            log.write_all(&info).unwrap();
            let desc = [0, (i % 4) as i32, 1];
            assert_eq!(
                random(
                    db,
                    info.as_mut_ptr(),
                    if i % 5 == 0 { null() } else { desc.as_ptr() }
                ),
                0
            );
            log.write_all(&info).unwrap();
            assert_eq!(edit(), 0);
            assert_eq!(edit_update(edited.as_mut_ptr(), info.as_mut_ptr()), 0);
            assert_eq!(edited, info);
            assert_eq!(edit_update(edited.as_mut_ptr(), edited.as_mut_ptr()), 0);
            assert_eq!(export(db, edited.as_mut_ptr(), i % 89), 0x1987e);
            assert_eq!(import(db, edited.as_mut_ptr(), i % 89), 0x1987e);
            assert_eq!(edited, info);
            let rc = append(&mut idx);
            assert_eq!(rc, if before == 100 { 0xe7e } else { 0 });
            if rc == 0 {
                assert_eq!(idx, before);
            }
            assert_eq!(updated(db, 2), 0);
            assert_eq!(updated(db, 1), i32::from(rc == 0));
            assert_eq!(updated(db, 1), 0);
            assert_eq!(fs::read(source).unwrap(), data);
            let saved = fs::read(store).unwrap();
            log.write_all(&(saved.len() as u64).to_le_bytes()).unwrap();
            log.write_all(&saved).unwrap();
            fixture_reload();
            assert_eq!(count(db, 1), (before + 1).min(100));
            fin(db);
            assert!(!APPLET.get());
        }
        STACK.store(0, Relaxed);
        // A failed persistence attempt keeps the record in memory only.
        fs::remove_file(source).unwrap();
        fs::remove_file(store).unwrap();
        fs::remove_dir("host").unwrap();
        fs::write("host", b"occupied").unwrap();
        fixture_reload();
        assert_eq!(append(null_mut()), 0);
        assert_eq!(count(db, 1), 1);
        assert_eq!(fs::read("host").unwrap(), b"occupied");
        assert_eq!(updated(db, 1), 1);
        fixture_reload();
        assert_eq!(count(db, 1), 0);
        fs::remove_file("host").unwrap();

        // Race the last free slots. An index is returned exactly once and
        // the file from the final writer must hold the entire population.
        let start = std::sync::Barrier::new(8);
        let mut accepted = std::thread::scope(|scope| {
            let workers = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        let mut slots = Vec::new();
                        for _ in 0..32 {
                            let mut index = -1;
                            match append(&mut index) {
                                0 => slots.push(index),
                                0xe7e => assert_eq!(index, -1),
                                result => panic!("unexpected append result {result}"),
                            }
                            assert!(!APPLET.get());
                        }
                        slots
                    })
                })
                .collect::<Vec<_>>();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        accepted.sort_unstable();
        assert!(accepted.into_iter().eq(0..100));
        fixture_reload();
        assert_eq!(count(db, 1), 100);
        log.write_all(&fs::read(store).unwrap()).unwrap();
        assert_eq!(dm_mii_standin(c"synthetic/cache".as_ptr()), 1);
    }
    let mut files = fs::read_dir("synthetic/cache")
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(files.len(), 12);
    for file in files {
        log.write_all(file.as_os_str().as_encoded_bytes()).unwrap();
        log.write_all(&fs::read(file).unwrap()).unwrap();
    }
    log.flush().unwrap();
}
