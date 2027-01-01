//! Generate synthetic files independent of the Objective-C parser and
//! compare the same host entry points before and after installation.
#[cfg(feo_port)]
#[path = "../metal_library.rs"]
mod foundation;
#[cfg(feo_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(feo_port)]
mod metal_library {
    pub(crate) use crate::foundation::{Id, Owned, objc_msgSend, sel_registerName, send, string};
    use core::ffi::{CStr, c_char};
    use std::ffi::CString;

    // Resolve the mock descriptor classes without defining any names
    // already supplied by system frameworks in this process.
    #[allow(non_snake_case)]
    pub(crate) unsafe fn objc_getClass(name: *const c_char) -> Id {
        let original = unsafe { CStr::from_ptr(name) };
        if let Some(class) = original.to_bytes().strip_prefix(b"MTL") {
            let tagged = CString::new([b"Probe".as_slice(), class].concat()).unwrap();
            return unsafe { crate::foundation::objc_getClass(tagged.as_ptr()) };
        }
        unsafe { crate::foundation::objc_getClass(name) }
    }
}
#[cfg(feo_port)]
#[path = "../metal_manifest.rs"]
mod metal_manifest;

use std::{
    ffi::{CString, c_char, c_void},
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

#[link(name = "z")]
unsafe extern "C" {
    fn gzopen(path: *const c_char, mode: *const c_char) -> *mut c_void;
    fn gzwrite(file: *mut c_void, buf: *const u8, len: u32) -> i32;
    fn gzclose(file: *mut c_void) -> i32;
    fn setup(root: *const c_char);
    fn run(index: i32, stage: *const c_char);
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn timed(rows: u32) -> u64;
}

fn cpath(file: &Path) -> CString {
    CString::new(file.as_os_str().as_encoded_bytes()).unwrap()
}

fn gzip(file: &Path, members: &[&[u8]]) {
    let file = cpath(file);
    for (i, bytes) in members.iter().enumerate() {
        let mode = if i == 0 { c"wb" } else { c"ab" };
        unsafe {
            let f = gzopen(file.as_ptr(), mode.as_ptr());
            assert!(!f.is_null());
            assert_eq!(
                gzwrite(f, bytes.as_ptr(), bytes.len() as u32),
                bytes.len() as i32
            );
            assert_eq!(gzclose(f), 0);
        }
    }
}

fn population(n: usize) -> String {
    use std::fmt::Write;
    let mut rows = String::with_capacity(n * 24);
    for i in 0..n {
        writeln!(rows, "stage\t{i:016x}").unwrap();
    }
    rows
}

fn make_manifest(root: &Path, i: usize) {
    let seed = root.join("pso_manifest.tsv.gz");
    let plain = root.join("pso_manifest.tsv");
    let mut extra = format!("# synthetic {i}\n\nold\nstage-{i}\nold\r\n");
    if i == 254 {
        extra += &population(70000);
    } else if i.is_multiple_of(9) {
        extra += &"x".repeat(65536 + i);
    }
    fs::write(&plain, "# plain\npresent\r\nold").unwrap();
    fs::write(root.join("user.tsv"), "old\n# comment\n").unwrap();
    gzip(
        &root.join("dl/pso_manifest.tsv.gz"),
        &[b"downloaded\r\n", b"old\n"],
    );
    gzip(&seed, &[extra.as_bytes(), b"", b"present"]);
    match i % 13 {
        0 => fs::remove_file(&seed).unwrap(),
        1 => gzip(&seed, &[b""]),
        2 => {
            let mut data = fs::read(&seed).unwrap();
            data.truncate(data.len() - 1 - i % 7);
            fs::write(&seed, data).unwrap();
        }
        3 => {
            let mut data = fs::read(&seed).unwrap();
            data.push(1);
            fs::write(&seed, data).unwrap();
        }
        4 => fs::write(&seed, b"\x1f\x8b").unwrap(),
        5 => fs::write(&seed, b"present\r\ninvalid\xff\n").unwrap(),
        6 => fs::write(&seed, b"").unwrap(),
        7 => gzip(&seed, &[b"pres", b"ent\n", extra.as_bytes()]),
        8 => gzip(&seed, &[b"present\r\n", b"x\n#y"]),
        _ => {}
    }
}

fn make_tables(root: &Path, i: usize) {
    let inputs = format!("table-{i}");
    let stamp = match i % 10 {
        0 => "inputs\tmissing\ttab".to_owned(),
        1 => format!("game\tother\ninputs\t{inputs}\n"),
        _ => format!("game\tspecimen\ninputs\told\ninputs\t{inputs}\n"),
    };
    fs::write(root.join("inputs.tsv"), stamp).unwrap();
    let suffix = match i % 7 {
        0 => "0",
        1 => "\r",
        2 => " 2026",
        3 => "\tbad",
        _ => "",
    };
    let head = format!("# chain b-fixture inputs {inputs}{suffix}\n");
    fs::write(
        root.join("c1_full.tsv"),
        format!("{head}  pixel \r\n vertex \n#empty\nvertex\n"),
    )
    .unwrap();
    let r = i % 18;
    let s = i % 34;
    let text = format!(
        "{head}bad\nvertex\twrong\nvertex\t{r}:{} s{s} 1:90 1:21x 7:+41 s31 s32 -1:1 16:2 3:-5\npixel\t5:67 s+5 6:8\tz\n",
        i * 17
    );
    fs::write(root.join("cb_extent.tsv"), text).unwrap();
}

fn checks(root: &Path) {
    let stages = [
        c"vertex",
        c"pixel",
        c"geometry",
        c"hull",
        c"domain",
        c"task",
        c"mesh",
        c"compute",
        c"raytracing",
        c"other",
        c"tess_evaluation",
        c"",
    ];
    for i in 0..256 {
        make_manifest(root, i);
        make_tables(root, i);
        unsafe { run(i as i32, stages[i % stages.len()].as_ptr()) };
        let user = fs::read(root.join("user.tsv")).unwrap();
        assert!(user.ends_with(format!("new-{i}\n").as_bytes()));
        println!("user {i} {user:?}");
    }
}

fn bench(root: &Path, label: &str) {
    let data = population(70_000);
    gzip(
        &root.join("pso_manifest.tsv.gz"),
        &[data.as_bytes(), b"present\n"],
    );
    fs::write(root.join("dl/pso_manifest.tsv.gz"), b"downloaded\n").unwrap();
    fs::write(root.join("user.tsv"), b"old\n").unwrap();
    // Darwin CLOCK_THREAD_CPUTIME_ID excludes time spent descheduled
    // while other comparison fixtures are compiling on the same host.
    let mut cpu = [0u64; 21];
    let start = Instant::now();
    for sample in &mut cpu {
        let before = unsafe { clock_gettime_nsec_np(16) };
        assert_eq!(unsafe { timed(10_000) }, 70_003);
        *sample = unsafe { clock_gettime_nsec_np(16) } - before;
    }
    let wall = start.elapsed().as_secs_f64() * 1e3 / cpu.len() as f64;
    cpu.sort_unstable();
    let median = cpu[cpu.len() / 2] as f64 / 1e6;
    println!(
        "{label} synthetic gzip manifest 70000 rows and 10000 duplicate demands {median:.3} ms median CPU, {wall:.3} ms mean wall/session"
    );
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().unwrap());
    fs::create_dir_all(root.join("dl")).unwrap();
    unsafe { setup(cpath(&root).as_ptr()) };
    if let Some(side) = args.next() {
        bench(&root, &side.to_string_lossy());
    } else {
        checks(&root);
    }
}
