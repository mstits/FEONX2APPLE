// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Guest profile database. Keep imported system records read-only and append
//! new records to a separate host file. No firmware assets are required.
use crate::force::{Entry, service};
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt, io::IntoRawFd},
    path::{Path, PathBuf},
    ptr,
    sync::{Mutex, MutexGuard, Once},
};

type Ptr = *mut c_void;
type Arg = *const c_void;
const OK: u32 = 0;
const NOT_FOUND: u32 = 0x87e;
const CANCELLED: u32 = 0xe7e;
const TEST_MODE: u32 = 0x1987e;
const CAPACITY: usize = 100;
const DEFAULTS: usize = 6;
const SIZE: usize = 0x58;
const CONSOLE_BYTES: usize = 0x1a98;
const HOST_HEADER: usize = 8;
const STORED: usize = 0x44;
const FILE_NAME: &str = "MiiDatabase.dat";

// The SDK's packed CharInfo is byte-aligned. Its 16-byte ID is followed by
// eleven UTF-16 code units and 50 one-byte attributes, including padding.
pub(super) type Record = [u8; SIZE];

unsafe extern "C" {
    fn close(fd: i32) -> i32;
    fn dm_entropy64() -> u64;
    fn dm_system_dir(fallback: *mut c_char, capacity: usize) -> *const c_char;
    fn dm_applet_enter(name: *const c_char);
    fn dm_applet_leave();
    fn dm_log(format: *const c_char, ...);
}

fn make_record(female: bool, fixed: Option<usize>) -> Record {
    let (lo, hi, color) = match fixed {
        Some(index) => (
            0x4d49_494e_4445_4641 + index as u64,
            0x554c_5444_4d48_4f53,
            2 * index as u8,
        ),
        None => unsafe { (dm_entropy64(), dm_entropy64(), 0) },
    };
    let mut r = [0; SIZE];
    r[..8].copy_from_slice(&lo.to_le_bytes());
    r[8..16].copy_from_slice(&hi.to_le_bytes());
    r[6] = r[6] & 0x0f | 0x40;
    r[8] = r[8] & 0x3f | 0x80;
    for (i, byte) in b"no name".iter().enumerate() {
        r[16 + 2 * i] = *byte;
    }
    #[rustfmt::skip]
    let attributes: [u8; SIZE - 38] = [
        0, color, u8::from(female), 64, 64, 0, 0, // identity and build
        0, 0, 0, 0,             // face
        33, 1, 0,               // hair
        2, 8, 4, 3, 4, 2, 12,  // eyes
        6, 1, 4, 3, 6, 2, 10,  // eyebrows
        1, 4, 9,                // nose
        23, 19, 4, 3, 13,      // mouth
        8, 0, 0, 4, 10,        // facial hair
        0, 8, 4, 10,           // glasses
        0, 4, 2, 20, 0,        // mole and reserved
    ];
    r[38..].copy_from_slice(&attributes);
    r
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_mii_default_charinfo(out: *mut Record) {
    if !out.is_null() {
        unsafe { out.write(make_record(false, Some(0))) };
    }
}

// Seven little-endian words encode the SDK fields in a different order.
// All ranges fit in a word. The last code unit stays zero even for full names.
fn unpack(data: &[u8]) -> Record {
    let mut words = [0u32; 7];
    for (word, chunk) in words.iter_mut().zip(data.as_chunks::<4>().0.iter()) {
        *word = u32::from_le_bytes(*chunk);
    }
    let bits = |i: usize, shift: u32, len: u32| ((words[i] >> shift) & ((1u32 << len) - 1)) as u8;
    let mut r = [0; SIZE];
    r[..16].copy_from_slice(&data[0x30..0x40]);
    r[16..36].copy_from_slice(&data[0x1c..0x30]);
    let attributes: [u8; SIZE - 38] = [
        bits(2, 22, 2),
        bits(5, 8, 4),
        bits(1, 7, 1),
        bits(0, 8, 7),
        bits(0, 16, 7),
        bits(0, 31, 1),
        bits(2, 14, 2),
        // Face, hair
        bits(5, 12, 4),
        bits(5, 16, 4),
        bits(5, 20, 4),
        bits(5, 24, 4),
        bits(0, 0, 8),
        bits(0, 24, 7),
        bits(0, 23, 1),
        // Eyes, eyebrows (the SDK adds three to the stored Y)
        bits(2, 8, 6),
        bits(1, 0, 7),
        bits(4, 21, 3),
        bits(4, 13, 3),
        bits(4, 5, 3),
        bits(5, 28, 4),
        bits(2, 24, 5),
        bits(3, 0, 5),
        bits(1, 8, 7),
        bits(6, 0, 4),
        bits(3, 29, 3),
        bits(6, 4, 4),
        bits(6, 8, 4),
        bits(6, 12, 4) + 3,
        // Nose, mouth
        bits(3, 8, 5),
        bits(6, 16, 4),
        bits(3, 16, 5),
        bits(2, 16, 6),
        bits(1, 16, 7),
        bits(6, 20, 4),
        bits(3, 21, 3),
        bits(3, 24, 5),
        // Facial hair, glasses, mole
        bits(1, 24, 7),
        bits(3, 13, 3),
        bits(3, 5, 3),
        bits(6, 24, 4),
        bits(4, 0, 5),
        bits(5, 0, 5),
        bits(2, 0, 7),
        bits(2, 29, 3),
        bits(4, 8, 5),
        bits(0, 15, 1),
        bits(6, 28, 4),
        bits(4, 16, 5),
        bits(4, 24, 5),
        0,
    ];
    r[38..].copy_from_slice(&attributes);
    r
}

pub(super) fn parse_console(bytes: &[u8]) -> Result<Vec<Record>, i32> {
    if bytes.len() != CONSOLE_BYTES || !bytes.starts_with(b"NFDB") {
        return Err(-1);
    }
    let count = bytes[0x1a95] as usize;
    if bytes[0x1a94] != 1 || count > CAPACITY {
        return Err(-2);
    }
    // CRC-16/CCITT with zero initialization and a big-endian trailer.
    let mut crc = 0u16;
    for &byte in &bytes[..0x1a96] {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x1021
            };
        }
    }
    if crc.to_be_bytes() != bytes[0x1a96..] {
        return Err(-3);
    }
    Ok(bytes[4..]
        .as_chunks::<STORED>()
        .0
        .iter()
        .take(count)
        .map(|record| unpack(record))
        .collect())
}

#[derive(Default)]
pub(super) struct Database {
    pub(super) rows: Vec<Record>,
    pub(super) own: usize,
    pub(super) changed: bool,
}

pub(super) static DATABASE: Mutex<Database> = Mutex::new(Database {
    rows: Vec::new(),
    own: 0,
    changed: false,
});

fn db() -> MutexGuard<'static, Database> {
    DATABASE.lock().unwrap_or_else(|e| e.into_inner())
}

fn system_dir() -> Option<PathBuf> {
    let mut scratch = [0; 1024];
    let raw = unsafe { dm_system_dir(scratch.as_mut_ptr(), scratch.len()) };
    if raw.is_null() {
        return None;
    }
    let bytes = unsafe { CStr::from_ptr(raw) }.to_bytes();
    (!bytes.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(bytes)))
}

fn read(path: &Path, max: usize) -> Option<Vec<u8>> {
    let f = File::open(path).ok()?;
    let mut bytes = Vec::new();
    f.take(max as u64 + 1).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

pub(super) fn load() -> Database {
    let mut db = Database::default();
    let Some(root) = system_dir() else {
        return db;
    };
    let path = root.join("save/8000000000000030").join(FILE_NAME);
    if let Some(bytes) = read(&path, CONSOLE_BYTES) {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        match parse_console(&bytes) {
            Ok(rows) => {
                db.own = rows.len();
                db.rows = rows;
                unsafe {
                    dm_log(
                        c"[dm] mii: %d Miis of the console's database from %s".as_ptr(),
                        db.own as i32,
                        name.as_ptr(),
                    )
                };
            }
            Err(code) => {
                let reason = match code {
                    -2 => c"an unknown version or count",
                    -3 => c"its CRC does not match",
                    _ => c"not a Mii database (size or NFDB)",
                };
                unsafe {
                    dm_log(
                        c"[dm] [RED] mii: %s is %s: the database stays empty".as_ptr(),
                        name.as_ptr(),
                        reason.as_ptr(),
                    )
                };
            }
        }
    }
    let path = root.join("host").join(FILE_NAME);
    if let Some(bytes) = read(&path, HOST_HEADER + CAPACITY * SIZE) {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        let count = bytes.get(5).copied().unwrap_or(0) as usize;
        if !bytes.starts_with(b"DMMI\x01")
            || count > CAPACITY - db.own
            || bytes.len() != HOST_HEADER + count * SIZE
        {
            unsafe {
                dm_log(c"[dm] [RED] mii: %s is not the host's Mii database, or does not fit beside the console's: its Miis are not listed".as_ptr(),name.as_ptr())
            };
        } else {
            db.rows
                .extend_from_slice(bytes[HOST_HEADER..].as_chunks::<SIZE>().0);
            unsafe {
                dm_log(
                    c"[dm] mii: %d Miis made in the host's editor, from %s".as_ptr(),
                    count as i32,
                    name.as_ptr(),
                )
            };
        }
    }
    db
}

fn load_once() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let fresh = load();
        *db() = fresh;
    });
}

// A unique sibling makes failed writes harmless to both the last good file
// and the imported system database. No shared temporary path is truncated.
fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("Invalid output directory"));
    }
    for i in 0..16 {
        let temp = dir.join(format!(".profile-{}-{i}", std::process::id()));
        let mut file = match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)
        {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            other => other?,
        };
        let result = file.write_all(bytes).and_then(|()| {
            // File::drop discards a delayed I/O failure. Consume the owned
            // descriptor exactly once and publish only on a successful close.
            if unsafe { close(file.into_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            fs::rename(&temp, path)
        });
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        return result;
    }
    Err(io::Error::other("No free temporary file"))
}

fn save(db: &Database) -> bool {
    let Some(root) = system_dir() else {
        return false;
    };
    let path = root.join("host").join(FILE_NAME);
    if path.as_os_str().len() >= 1024 {
        return false;
    }
    let rows = &db.rows[db.own..];
    let mut bytes = Vec::with_capacity(HOST_HEADER + rows.len() * SIZE);
    bytes.extend_from_slice(b"DMMI\x01");
    bytes.extend_from_slice(&[rows.len() as u8, 0, 0]);
    bytes.extend_from_slice(rows.as_flattened());
    if publish(&path, &bytes).is_err() {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        unsafe {
            dm_log(
                c"[dm] [RED] mii: cannot write %s: the Mii is kept for this run only".as_ptr(),
                name.as_ptr(),
            )
        };
        return false;
    }
    true
}

extern "C" fn initialize(_: Ptr) -> u32 {
    load_once();
    let (own, added) = {
        let db = db();
        (db.own as i32, (db.rows.len() - db.own) as i32)
    };
    unsafe {
        dm_log(c"[dm] mii: Database::Initialize (the six default Miis, %d of the console's own, %d made in the host's editor)".as_ptr(),own,added)
    };
    OK
}
extern "C" fn finalize(_: Ptr) {}
extern "C" fn available(_: Arg) -> i32 {
    1
}
extern "C" fn updated(_: Ptr, source: i32) -> i32 {
    i32::from(source & 1 != 0 && std::mem::take(&mut db().changed))
}
extern "C" fn full(_: Arg) -> i32 {
    i32::from(db().rows.len() >= CAPACITY)
}
extern "C" fn count(_: Arg, source: i32) -> i32 {
    let saved = if source & 1 != 0 { db().rows.len() } else { 0 };
    let defaults = if source & 2 != 0 { DEFAULTS } else { 0 };
    (saved + defaults) as i32
}

// All guest destinations can be unaligned. A CharInfoElement stores a u32
// immediately after the 88-byte CharInfo. Database entries precede defaults.
unsafe fn list(out: *mut i32, buf: *mut u8, n: i32, source: i32, tagged: bool) -> u32 {
    let capacity = if buf.is_null() { 0 } else { n.max(0) as usize };
    let stride = SIZE + if tagged { 4 } else { 0 };
    let mut k = 0;
    let mut emit = |row: Record, tag: u32| {
        let dst = unsafe { buf.add(k * stride) };
        unsafe {
            dst.cast::<Record>().write(row);
            if tagged {
                dst.add(SIZE).cast::<u32>().write_unaligned(tag);
            }
        }
        k += 1;
    };
    let mut left = capacity;
    if source & 1 != 0 {
        let db = db();
        for &row in db.rows.iter().take(left) {
            emit(row, 0);
            left -= 1;
        }
    }
    if source & 2 != 0 {
        for i in 0..left.min(DEFAULTS) {
            emit(make_record(i >= 3, Some(i)), 1);
        }
    }
    if !out.is_null() {
        unsafe { out.write_unaligned(k as i32) };
    }
    OK
}
unsafe extern "C" fn get_elements(_: Ptr, out: *mut i32, buf: *mut u8, n: i32, source: i32) -> u32 {
    unsafe { list(out, buf, n, source, true) }
}
unsafe extern "C" fn get(_: Ptr, out: *mut i32, buf: *mut u8, n: i32, source: i32) -> u32 {
    unsafe { list(out, buf, n, source, false) }
}

unsafe fn locate(database: &Database, info: *const Record) -> Option<usize> {
    if info.is_null() {
        return None;
    }
    let id = unsafe { info.cast::<[u8; 16]>().read() };
    database.rows.iter().position(|row| row[..16] == id)
}
unsafe extern "C" fn index(_: Arg, out: *mut i32, info: *const Record) -> u32 {
    let pos = unsafe { locate(&db(), info) };
    if !out.is_null() {
        unsafe { out.write_unaligned(pos.map_or(-1, |i| i as i32)) };
    }
    if pos.is_some() { OK } else { NOT_FOUND }
}
unsafe extern "C" fn latest(_: Arg, info: *mut Record, source: i32) -> u32 {
    if source & 1 == 0 {
        return NOT_FOUND;
    }
    let db = db();
    if let Some(pos) = unsafe { locate(&db, info) } {
        unsafe { info.write(db.rows[pos]) };
        OK
    } else {
        NOT_FOUND
    }
}
unsafe extern "C" fn random(_: Ptr, out: *mut Record, desc: *const i32) -> u32 {
    let female = !desc.is_null() && unsafe { desc.add(1).read_unaligned() == 1 };
    if !out.is_null() {
        unsafe { out.write(make_record(female, None)) };
    }
    OK
}
unsafe extern "C" fn build_default(_: Arg, out: *mut Record, which: i32) -> u32 {
    let idx = if (which as usize) < DEFAULTS {
        which as usize
    } else {
        0
    };
    if !out.is_null() {
        unsafe { out.write(make_record(which >= 3, Some(idx))) };
    }
    OK
}
extern "C" fn format(_: Ptr) -> u32 {
    OK
}
extern "C" fn import(_: Ptr, _: Arg, size: usize) -> u32 {
    unsafe {
        dm_log(
            c"[dm] [RED] mii: Database::Import of %zu bytes refused (the host has no test mode)"
                .as_ptr(),
            size,
        )
    };
    TEST_MODE
}
extern "C" fn export(_: Arg, _: Ptr, _: usize) -> u32 {
    unsafe { dm_log(c"[dm] [RED] mii: Database::Export refused".as_ptr()) };
    TEST_MODE
}

struct Editor;
impl Editor {
    fn enter() -> Self {
        unsafe { dm_applet_enter(c"Mii editor".as_ptr()) };
        Self
    }
}
impl Drop for Editor {
    fn drop(&mut self) {
        unsafe { dm_applet_leave() }
    }
}

unsafe extern "C" fn append(out: *mut i32) -> u32 {
    let _editor = Editor::enter();
    load_once();
    let mut db = db();
    if db.rows.len() >= CAPACITY {
        drop(db);
        unsafe { dm_log(c"[dm] mii: AppendMii: the database is full (cancelled)".as_ptr()) };
        return CANCELLED;
    }
    let idx = db.rows.len() as i32;
    db.rows.push(make_record(false, None));
    db.changed = true;
    let suffix = if save(&db) { c"" } else { c" (this run only)" };
    drop(db);
    unsafe {
        if !out.is_null() {
            out.write_unaligned(idx);
        }
        dm_log(
            c"[dm] mii: AppendMii: the default Mii is added as database entry %d%s".as_ptr(),
            idx,
            suffix.as_ptr(),
        );
    }
    OK
}
extern "C" fn edit() -> u32 {
    let _editor = Editor::enter();
    unsafe { dm_log(c"[dm] mii: ShowMiiEdit (the host has no Mii editor)".as_ptr()) };
    OK
}
unsafe extern "C" fn edit_update(out: *mut Record, input: *const Record) -> u32 {
    let _editor = Editor::enter();
    if !out.is_null() && !input.is_null() && !ptr::eq(out, input) {
        unsafe { ptr::copy(input, out, 1) };
    }
    unsafe {
        dm_log(
            c"[dm] mii: EditAndUpdateMii (the host has no Mii editor: the Mii is kept as it was)"
                .as_ptr(),
        )
    };
    OK
}

// System-data readers require every record to be populated. All parts in a
// file point at a single zlib stored block of 32 zeros. That block is one
// blank 8x4 texture or a degenerate indexed triangle, with no artwork.
fn blank_data(shape: bool) -> Vec<u8> {
    let (kinds, count, stride, offset) = if shape {
        (12, 857, 0x58, 0x14de0)
    } else {
        (11, 327, 0x1c, 0x2430)
    };
    let mut buf = vec![0; offset + 43];
    let start = 12 + 8 * kinds;
    for word in buf[12..start].as_chunks_mut::<4>().0.iter_mut() {
        word.copy_from_slice(&4096u32.to_le_bytes());
    }
    for entry in buf[start..start + count * stride].chunks_exact_mut(stride) {
        entry[..4].copy_from_slice(&(offset as u32).to_le_bytes());
        entry[4] = 32;
        entry[8] = 43;
        if shape {
            entry[9 * 4] = 8;
            entry[14 * 4] = 16;
            entry[15 * 4] = 6;
        } else {
            entry[0x14] = 8;
            entry[0x16] = 4;
            entry[0x19] = 1;
        }
    }
    buf[offset..offset + 7].copy_from_slice(&[0x78, 1, 1, 32, 0, !32, 0xff]);
    buf[offset + 39..].copy_from_slice(&[0, 32, 0, 1]);
    buf
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_mii_standin(raw: *const c_char) -> i32 {
    static CACHE: Mutex<Option<(PathBuf, bool)>> = Mutex::new(None);
    if raw.is_null() {
        return 0;
    }
    let dir = Path::new(OsStr::from_bytes(unsafe { CStr::from_ptr(raw) }.to_bytes()));
    if dir.as_os_str().is_empty() {
        return 0;
    }
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((last, ok)) = cache.as_ref()
        && last.as_os_str() == dir.as_os_str()
    {
        return i32::from(*ok);
    }
    let mut ok = true;
    let mut write = |name: String, bytes: &[u8]| {
        let path = dir.join(name);
        if publish(&path, bytes).is_err() {
            let p = CString::new(path.as_os_str().as_bytes()).unwrap();
            unsafe {
                dm_log(
                    c"[dm] [RED] mii: cannot write the Mii model stand-in %s".as_ptr(),
                    p.as_ptr(),
                )
            };
            ok = false;
        }
    };
    let texture = blank_data(false);
    for prefix in [
        "NXTextureLow",
        "NXTextureMid",
        "OunceTextureLow",
        "OunceTextureMid",
        "OunceTextureHigh",
    ] {
        for format in ["Linear", "SRGB"] {
            write(format!("{prefix}{format}.dat"), &texture);
        }
    }
    let shape = blank_data(true);
    for level in ["Mid", "High"] {
        write(format!("Shape{level}.dat"), &shape);
    }
    unsafe {
        dm_log(c"[dm] mii: Mii model system data is the host's stand-in (every texture part one blank 8x4 texture, every shape one degenerate triangle: Mii heads draw nothing) in %s".as_ptr(),raw)
    };
    *cache = Some((dir.to_owned(), ok));
    i32::from(ok)
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
#[rustfmt::skip]
static feo_profile_services: [Entry; 18] = [
    service!(c"_ZN2nn3mii8Database10InitializeEv", c"mii:u service; the host's database: the six default Miis, the console's own when supplied, those made in AppendMii", initialize(Ptr) -> u32),
    service!(c"_ZN2nn3mii8Database8FinalizeEv", c"mii:u service; nothing to release", finalize(Ptr)),
    service!(c"_ZNK2nn3mii8Database11IsAvailableEv", c"mii:u service; always available", available(Arg) -> i32),
    service!(c"_ZN2nn3mii8Database9IsUpdatedEi", c"mii:u service; true once after AppendMii added a Mii", updated(Ptr, i32) -> i32),
    service!(c"_ZNK2nn3mii8Database14IsFullDatabaseEv", c"mii:u service; full at 100 Miis", full(Arg) -> i32),
    service!(c"_ZNK2nn3mii8Database8GetCountEi", c"mii:u service; the database's Miis and the six default ones", count(Arg, i32) -> i32),
    service!(c"_ZN2nn3mii8Database3GetEPiPNS0_15CharInfoElementEii", c"mii:u service; the database's Miis and the six default ones", get_elements(Ptr, *mut i32, *mut u8, i32, i32) -> u32),
    service!(c"_ZN2nn3mii8Database3GetEPiPNS0_8CharInfoEii", c"mii:u service; the database's Miis and the six default ones", get(Ptr, *mut i32, *mut u8, i32, i32) -> u32),
    service!(c"_ZNK2nn3mii8Database8GetIndexEPiRKNS0_8CharInfoE", c"mii:u service; the Mii's place in the console's database", index(Arg, *mut i32, *const Record) -> u32),
    service!(c"_ZNK2nn3mii8Database12UpdateLatestEPNS0_8CharInfoEi", c"mii:u service; the database's copy of the Mii", latest(Arg, *mut Record, i32) -> u32),
    service!(c"_ZN2nn3mii8Database11BuildRandomEPNS0_8CharInfoERKNS0_10RandomDescE", c"mii:u service; the default Mii", random(Ptr, *mut Record, *const i32) -> u32),
    service!(c"_ZNK2nn3mii8Database12BuildDefaultEPNS0_8CharInfoEi", c"mii:u service; default Mii <index>", build_default(Arg, *mut Record, i32) -> u32),
    service!(c"_ZN2nn3mii8Database6FormatEv", c"mii:u service; the database is already empty", format(Ptr) -> u32),
    service!(c"_ZN2nn3mii8Database6ImportEPKvm", c"mii:u service; importing needs the system's test mode", import(Ptr, Arg, usize) -> u32),
    service!(c"_ZNK2nn3mii8Database6ExportEPvm", c"mii:u service; nothing to export", export(Arg, Ptr, usize) -> u32),
    service!(c"_ZN2nn3mii9AppendMiiEPi", c"MiiEdit applet; the default Mii is made and added", append(*mut i32) -> u32),
    service!(c"_ZN2nn3mii11ShowMiiEditEv", c"MiiEdit applet; closed at once", edit() -> u32),
    service!(c"_ZN2nn3mii16EditAndUpdateMiiEPNS0_8CharInfoERKS1_", c"MiiEdit applet; closed with no change", edit_update(*mut Record, *const Record) -> u32),
];
