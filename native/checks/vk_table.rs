//! Byte-level comparisons against the pinned Vulkan TSV reader and lookup.
#[path = "../vk_table.rs"]
mod vk_table;

use std::{
    cell::RefCell,
    ffi::{CStr, CString, c_char, c_void},
    fmt::Write,
    fs,
    path::Path,
    ptr, slice,
};
use vk_table::ShaderInfo;

type File = *mut c_void;
type Text = *const c_char;

#[repr(C)]
#[derive(Default)]
struct Table {
    rows: *mut ShaderInfo,
    count: i32,
}

unsafe extern "C" {
    fn test_read(table: *mut Table, reference: i32, file: File, dir: Text, fail: i32) -> i32;
    fn test_find(table: *const Table, reference: i32, key: Text) -> *const ShaderInfo;
    fn test_resources(info: *mut ShaderInfo, reference: i32, column: *mut c_char) -> i32;
    fn fmemopen(data: *mut c_void, size: usize, mode: Text) -> File;
    fn tmpfile() -> File;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn fclose(file: File) -> i32;
    fn malloc(size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

thread_local! {
    static LOG: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
    static TRAILER: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn capture(message: Text) {
    let bytes = unsafe { CStr::from_ptr(message) }.to_bytes();
    LOG.with_borrow_mut(|log| log.push(bytes.to_owned()));
}

fn messages() -> Vec<Vec<u8>> {
    LOG.take()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_msl_trailer_read(
    path: Text,
    out: *mut *mut c_void,
    size: *mut usize,
) -> i32 {
    assert_eq!(unsafe { CStr::from_ptr(path) }, c"vk/vk_shaders.tsv");
    TRAILER.with_borrow(|trailer| {
        let Some(bytes) = trailer else { return 0 };
        unsafe {
            let buffer = malloc(bytes.len() + 1).cast::<u8>();
            assert!(!buffer.is_null());
            buffer.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            buffer.add(bytes.len()).write(0);
            out.write(buffer.cast());
            size.write(bytes.len());
        }
        1
    })
}

impl Table {
    fn rows(&self) -> &[ShaderInfo] {
        if self.count == 0 {
            return &[];
        }
        assert!(self.count > 0 && !self.rows.is_null());
        unsafe { slice::from_raw_parts(self.rows, self.count as usize) }
    }

    fn read(&mut self, reference: i32, input: &mut [u8]) {
        unsafe {
            let f = if input.is_empty() {
                tmpfile()
            } else {
                fmemopen(input.as_mut_ptr().cast(), input.len(), c"r".as_ptr())
            };
            assert!(!f.is_null());
            test_read(self, reference, f, ptr::null(), 0);
            assert_eq!(fclose(f), 0);
        }
    }

    fn find(&self, reference: i32, bytes: &[u8]) -> Option<usize> {
        assert!(bytes.len() >= 16);
        let hit = unsafe { test_find(self, reference, bytes.as_ptr().cast()) };
        if hit.is_null() {
            return None;
        }
        let index = (hit.addr() - self.rows.addr()) / size_of::<ShaderInfo>();
        let row = &self.rows()[index];
        assert!(ptr::eq(row, hit));
        assert_eq!(row.key[..16], bytes[..16]);
        Some(index)
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        // Same ownership contract as the pinned teardown.
        unsafe {
            for row in self.rows() {
                free(row.res.cast());
            }
            free(self.rows.cast());
        }
    }
}

fn same_shader(a: &ShaderInfo, b: &ShaderInfo) {
    assert_eq!(a.nres, b.nres);
    assert_eq!(a.res.is_null(), a.nres == 0);
    assert_eq!(b.res.is_null(), b.nres == 0);
    unsafe {
        if a.nres != 0 {
            let n = a.nres as usize;
            assert_eq!(
                slice::from_raw_parts(a.res, n),
                slice::from_raw_parts(b.res, n)
            );
        }
        // Compare every named field without comparing allocator addresses
        // or indeterminate C padding. The temporary record owns no data.
        let mut expected = ptr::read(a);
        expected.res = b.res;
        assert_eq!(&expected, b);
    }
}

#[derive(Default)]
struct Pair {
    pinned: Table,
    installed: Table,
}

impl Pair {
    fn verify(&self) {
        assert_eq!(self.pinned.count, self.installed.count);
        for (a, b) in self.pinned.rows().iter().zip(self.installed.rows()) {
            same_shader(a, b);
            // bsearch's first comparison may hit any duplicate. Compare the
            // selected index as well as the exact contents of all entries.
            let hit = self.pinned.find(1, &a.key);
            assert!(hit.is_some());
            assert_eq!(hit, self.installed.find(0, &a.key));
        }
        for key in [[0; 16], [b'x'; 16], [0xff; 16]] {
            assert_eq!(self.pinned.find(1, &key), self.installed.find(0, &key));
        }
    }

    fn append(&mut self, bytes: &[u8]) -> usize {
        self.pinned.read(1, &mut bytes.to_vec());
        let expected = messages();
        self.installed.read(0, &mut bytes.to_vec());
        assert_eq!(messages(), expected);
        self.verify();
        expected.len()
    }

    fn load(&mut self, dir: Option<&CStr>, fail: bool, success: bool) {
        let dir = dir.map_or(ptr::null(), CStr::as_ptr);
        unsafe {
            let rc = test_read(&mut self.pinned, 1, ptr::null_mut(), dir, i32::from(fail));
            assert_eq!(rc, i32::from(success));
            let expected = messages();
            assert_eq!(
                test_read(
                    &mut self.installed,
                    0,
                    ptr::null_mut(),
                    dir,
                    i32::from(fail)
                ),
                rc
            );
            assert_eq!(messages(), expected);
        }
        self.verify();
    }
}

fn check_column(text: Option<&[u8]>, valid: bool) {
    fn parse(text: Option<&[u8]>, reference: i32, valid: bool) -> (ShaderInfo, Vec<u8>) {
        // Model a reused record whose previous allocation was already freed.
        let mut shader = ShaderInfo {
            nres: 7,
            res: ptr::dangling_mut(),
            ..ShaderInfo::default()
        };
        shader.key[..16].copy_from_slice(b"synthetic_module");
        let mut bytes = text.unwrap_or_default().to_vec();
        bytes.push(0);
        let p = if text.is_none() {
            ptr::null_mut()
        } else {
            bytes.as_mut_ptr().cast()
        };
        assert_eq!(
            unsafe { test_resources(&mut shader, reference, p) },
            i32::from(valid)
        );
        (shader, bytes)
    }
    let (a, left) = parse(text, 1, valid);
    let errors = messages();
    let (b, right) = parse(text, 0, valid);
    assert_eq!(messages(), errors);
    assert_eq!(errors.len(), usize::from(!valid));
    assert_eq!(left, right);
    same_shader(&a, &b);
    unsafe {
        free(a.res.cast());
        free(b.res.cast());
    }
}

fn valid_stage(seed: usize) -> String {
    let sig = format!("{seed:016x}");
    let data = format!("32,{sig}");
    let domain = seed / 11 % 2 + 3;
    match seed % 11 {
        0 => "vert".into(),
        1 => "frag".into(),
        2 => format!("comp:00001,{},65535", seed + 1),
        3 => format!("geomvp:{}", seed % 32),
        4 => format!("geom:{},3,256,{},255", seed % 3 + 1, seed % 256 + 1),
        5 => format!("vert:g:4294967292,4294967295,0=2,31={seed},0={seed}"),
        6 => format!("vert:{data};g:32,{seed},7=512"),
        7 => format!("tesc:{},{domain},3,1,{data},0,{sig},{data}", seed % 32 + 1),
        8 => format!("tese:{domain},{data},0,{sig}"),
        9 => format!("vert:{data},"),
        _ => format!("vert:65535,{sig},;g:4,0,31={seed}"),
    }
}

fn valid_resource(seed: usize) -> String {
    let kind = b"ubtscpUBTSoq"[seed % 12] as char;
    let slot = match kind {
        'o' => 31,
        's' | 'c' => seed % 16,
        _ => seed % 31,
    };
    let mut token = format!("{kind}:{}.{}={slot}", seed % 8, seed % 128);
    if kind.is_ascii_uppercase() {
        write!(
            token,
            "*{}",
            if seed & 16 == 0 {
                4096
            } else {
                seed % 4096 + 1
            }
        )
        .unwrap();
        if seed & 32 != 0 {
            write!(token, "@{}", 65535 - seed % 65536).unwrap();
        }
    } else if matches!(kind, 'u' | 'b' | 't') {
        write!(token, "*{}", 31 - slot).unwrap();
    } else if matches!(kind, 's' | 'c') {
        write!(token, "*{}", 16 - slot).unwrap();
    }
    token
}

const BAD_STAGES: &[&str] = &[
    "",
    "not-a-stage",
    " frag",
    "vert ",
    "frag:",
    "geomvp:-1",
    "geomvp:32",
    "geomvp:1,",
    "comp:0,1,1",
    "comp:1,65536,3",
    "comp:1,+1,1",
    "comp:1,1,1,1",
    "geom:4,1,1,1,1",
    "geom:1,3,257,2,1",
    "geom:1,1,1,1,256",
    "geom:1,1,1,1,0",
    "vert:g:0,0",
    "vert:g:3,0",
    "vert:g:4,4294967296",
    "vert:g:4,2,32=1",
    "vert:g:4,2,1=",
    "vert:g:4,18446744073709551616",
    "vert:g:4294967296,4",
    "vert:0,0123456789abcdef",
    "vert:1,0123456789ABCDEF",
    "vert:1,0123456789abcdef0",
    "vert:1,0123456789abcde",
    "vert:1,0123456789abcdef;g:2,1",
    "tesc:33,3,1,1,",
    "tesc:1,2,1,1,1,0123456789abcdef",
    "tese:5,16,0123456789abcdef,0,0123456789abcdef",
    "tese:3,0,0123456789abcdef,0,0123456789abcdef;",
];
const BAD_RESOURCES: &[&str] = &[
    "x:0.0=0",
    "u",
    "u:0.1=",
    "t:1.2=3junk",
    "s:0.1=16",
    "u:8.0=0",
    "u:1.128=1",
    "u:0.0=31",
    "u:1.-1=0",
    "t:0.0=0*0",
    "t:0.0=30*2",
    "c:0.0=15*2",
    "t:1.2=3@4",
    "T:0.0=0*4097",
    "S:0.1=0@65536",
    "T:0.0=31",
    "B:0.0=0@2*1",
    "T:0.1=0*",
    "q:0.0=0*2",
    "p:0.0=1*2",
    "o:0.1=32",
    "o:0.0=1*2",
    "B:1.2=0@",
    "u:1.0=4294967296",
    "t:0.1=00000000000000000000000065536",
    "t:1.0=0\u{b}",
];

fn trials() {
    check_column(None, true);
    check_column(Some(b""), true);
    check_column(Some(b"  \r  "), true);
    for i in 0..512 {
        let mut pair = Pair::default();
        let key = format!("{i:016x}");
        let stage = valid_stage(i);
        let good = format!(
            " \r {}  {} \r{} ",
            valid_resource(i),
            valid_resource(i + 1),
            valid_resource(i + 7)
        );
        let bad = format!("{good}{} t:0.0=1", BAD_RESOURCES[i % BAD_RESOURCES.len()]);
        check_column(Some(good.as_bytes()), true);
        check_column(Some(bad.as_bytes()), false);
        let bad_stage = BAD_STAGES[i % BAD_STAGES.len()];
        let metal = "m".repeat(i % 55);
        let meta = format!("\tsource\t{:016x}\t{metal}", i * 17);
        let row = format!(
            "# metadata\r\n\n{key}\t{stage}\t{good}{meta}\r\n{key}\t{bad_stage}\t\n\
             {key}\tfrag\t{bad}\nshort\tvert\t\n{key}\tfrag\n{key}\tvert\t"
        );
        assert_eq!(pair.append(row.as_bytes()), 4, "{row}");
        assert_eq!(pair.installed.count, 2);
        // Append to the same table, changing duplicate groups and exercising
        // all legacy column counts, embedded NULs and non-UTF8 metadata.
        let mut second = format!(
            "{:016x}\tfrag\t\tpath\t{key}\n{key}\tvert\t\tpath\t{key}\t\n",
            513 - i
        )
        .into_bytes();
        second.extend_from_slice(b"raw-identifier-\xff\tvert\tB:0.1=2\0trash\n\0\n");
        second.extend_from_slice(b"0123456789abcdef\tfrag\t\tpath\t0123456789abcdef\tfn\xfe\r");
        assert_eq!(pair.append(&second), 1);
        assert_eq!(pair.installed.count, 6);
    }
}

// Alter one field boundary or byte at a time. Both the accepted metadata
// and every rejection diagnostic must match the reference byte for byte.
fn edits() {
    let replacements = [
        b'\t', b'\r', 0, b' ', b';', b',', b'@', b'=', b':', b'0', b'9', b'X', 0xfe,
    ];
    for seed in 0..256 {
        let mut batch = Vec::new();
        let original = format!(
            "{seed:016x}\t{}\t{} {}\tpath\t{seed:016x}\tfn_{seed}",
            valid_stage(seed),
            valid_resource(seed),
            valid_resource(seed + 7),
        );
        for (index, &byte) in replacements.iter().enumerate() {
            let mut row = original.as_bytes().to_owned();
            let at = 16 + (index * 29 + seed * 11) % (row.len() - 16);
            match (seed + index) % 3 {
                0 => row[at] = byte,
                1 => row.truncate(at),
                _ => row.insert(at, byte),
            }
            batch.extend(row);
            batch.push(b'\n');
        }
        Pair::default().append(&batch);
    }
}

fn lookup_benchmark(pair: &Pair) {
    let rows = pair.pinned.rows();
    let keys: Vec<_> = (0..rows.len())
        .map(|i| rows[i * 701 % rows.len()].key)
        .collect();
    // Use the caller's CPU time on Darwin. Alternate the starting side so
    // simultaneous builds and clock changes affect the samples less.
    const CLOCK_THREAD_CPUTIME_ID: u32 = 16;
    let tests = [("pinned", &pair.pinned, 1), ("Rust", &pair.installed, 0)];
    let mut samples = [[0u64; 2]; 7];
    for (round, sample) in samples.iter_mut().enumerate() {
        for side in [round % 2, 1 - round % 2] {
            let (_, table, reference) = tests[side];
            let start = unsafe { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) };
            for _ in 0..8 {
                for key in &keys {
                    std::hint::black_box(unsafe {
                        test_find(table, reference, key.as_ptr().cast())
                    });
                }
            }
            sample[side] = unsafe { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) } - start;
        }
    }
    for (side, (label, _, _)) in tests.into_iter().enumerate() {
        let mut timings = samples.map(|sample| sample[side]);
        timings.sort_unstable();
        let nanos = timings[3] as f64 / (8 * keys.len()) as f64;
        println!("Vulkan shader lookup {label} median {nanos:.1} CPU ns per hit");
    }
}

fn growth() {
    let mut pair = Pair::default();
    pair.append(b"");
    let mut text = String::new();
    for index in 0..4096 {
        let key = (index * 139) % 1024;
        writeln!(
            text,
            "{key:016x}\t{}\t{}\tpath\t{index:016x}\tfn_{index}",
            valid_stage(index),
            valid_resource(index)
        )
        .unwrap();
    }
    assert_eq!(pair.append(text.as_bytes()), 0);
    assert_eq!(pair.installed.count, 4096);
    let mut long = String::from("large-column-000\tfrag\t");
    for index in 0..1024 {
        write!(long, "{}    ", valid_resource(index)).unwrap();
    }
    assert_eq!(pair.append(long.as_bytes()), 0);
    let index = pair.installed.find(0, b"large-column-000").unwrap();
    assert_eq!(pair.installed.rows()[index].nres, 1024);
    if std::env::var("FEO_BENCH").as_deref() == Ok("1") {
        lookup_benchmark(&pair);
    }

    // Compare both halves of the fixed-size key, including unsigned bytes.
    let mut raw = Vec::new();
    for byte in (1..=255u8).rev() {
        if matches!(byte, b'\t' | b'\n' | b'#') {
            continue;
        }
        for position in [0, 7, 8, 15] {
            let mut id = [b'x'; 16];
            id[position] = byte;
            raw.extend(id);
            raw.extend_from_slice(b"\tvert\t\n");
        }
    }
    assert_eq!(Pair::default().append(&raw), 0);
}

fn loader(root: &Path) {
    let mut pair = Pair::default();
    let data = b"0000000000000012\tvert\tu:0.0=1\n";
    let dir = CString::new(root.as_os_str().as_encoded_bytes()).unwrap();
    pair.load(None, false, false);
    pair.load(Some(c""), false, false);
    TRAILER.set(Some(Vec::new()));
    pair.load(None, false, true);
    TRAILER.set(Some(data.to_vec()));
    pair.load(None, true, false);
    pair.load(Some(c""), false, true);
    // An explicit directory suppresses trailer fallback when the TSV is absent.
    pair.load(Some(&dir), false, false);
    fs::create_dir_all(root.join("vk")).unwrap();
    fs::write(
        root.join("vk/vk_shaders.tsv"),
        b"0000000000000003\tfrag\t\n",
    )
    .unwrap();
    pair.load(Some(&dir), false, true);
    assert_eq!(pair.installed.count, 2);
    assert!(pair.installed.find(0, b"0000000000000003").is_some());
    fs::remove_file(root.join("vk/vk_shaders.tsv")).unwrap();
}

fn main() {
    let root = std::env::args_os().nth(1).unwrap();
    loader(Path::new(&root).join("tables").as_path());
    trials();
    edits();
    growth();
    println!(
        "Vulkan shader table: 512 append rounds, 3328 edits, 1027 resource columns, 4097-row growth and disk/trailer checks passed"
    );
}
