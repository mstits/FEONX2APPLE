// SPDX-License-Identifier: MIT
//! Differential tests against the pinned C Metal archive trimmer. The binary
//! fixtures follow ArchiveTrim in dm/tools/tests/test_pso_offline.py, including
//! its malformed layouts, without loading Python, a game, or a shader cache.
#![cfg(target_os = "macos")]

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{CStr, CString, c_char, c_void},
    fmt::Write,
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::Command,
    ptr,
    time::{Duration, Instant},
};

type Trim = unsafe extern "C" fn(*const c_char, *const c_char) -> *const c_char;
struct Trimmer {
    handle: *mut c_void,
    trim: Trim,
}

fn path(p: &Path) -> CString {
    CString::new(p.as_os_str().as_encoded_bytes()).unwrap()
}

impl Trimmer {
    fn build(cmd: &mut Command, output: &Path) -> Result<Self> {
        ensure!(
            cmd.arg("-o").arg(output).status()?.success(),
            "{cmd:?} failed"
        );
        // SAFETY: Only load the just-built test library in our private directory.
        let handle =
            unsafe { libc::dlopen(path(output).as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        ensure!(!handle.is_null(), "Cannot load {}", output.display());
        // SAFETY: Both implementations export the exact ABI in nvn_arch_trim.h.
        let symbol = unsafe { libc::dlsym(handle, c"arch_trim".as_ptr()) };
        ensure!(
            !symbol.is_null(),
            "Missing arch_trim in {}",
            output.display()
        );
        let trim = unsafe { std::mem::transmute::<*mut c_void, Trim>(symbol) };
        Ok(Self { handle, trim })
    }

    fn call(&self, src: Option<&Path>, dst: Option<&Path>) -> (Duration, Option<&CStr>) {
        let src = src.map(path);
        let dst = dst.map(path);
        let from = src.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let to = dst.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let start = Instant::now();
        // SAFETY: These paths live through the call and no other thread writes
        // to our input. Only the Rust implementation is tested with nulls.
        let why = unsafe { (self.trim)(from, to) };
        let elapsed = start.elapsed();
        // Non-null diagnostics are constant C strings in the loaded library.
        (
            elapsed,
            (!why.is_null()).then(|| unsafe { CStr::from_ptr(why) }),
        )
    }

    fn compact(&self, src: &Path, dst: &Path) -> Result<(Duration, Vec<u8>)> {
        let (elapsed, why) = self.call(Some(src), Some(dst));
        ensure!(why.is_none(), "unexpected trim failure: {why:?}");
        let bytes = fs::read(dst)?;
        fs::remove_file(dst)?;
        Ok((elapsed, bytes))
    }

    fn reject(&self, src: &Path, dst: &Path) -> Result<()> {
        ensure!(
            self.call(Some(src), Some(dst)).1.is_some(),
            "invalid input accepted"
        );
        ensure!(
            !dst.try_exists()? && !dst.is_symlink(),
            "partial result left behind"
        );
        Ok(())
    }
}

impl Drop for Trimmer {
    fn drop(&mut self) {
        // SAFETY: This handle came from dlopen above and is owned by self.
        unsafe {
            libc::dlclose(self.handle);
        }
    }
}

fn write(bytes: &mut [u8], offset: usize, v: &[u8]) {
    bytes[offset..offset + v.len()].copy_from_slice(v);
}
fn fields(bytes: &mut [u8], offset: usize, values: &[usize]) {
    for (i, n) in values.iter().enumerate() {
        write(bytes, offset + i * 8, &n.to_le_bytes())
    }
}
fn u32s(bytes: &mut [u8], offset: usize, values: &[u32]) {
    for (i, n) in values.iter().enumerate() {
        write(bytes, offset + i * 4, &n.to_le_bytes())
    }
}
fn locate(bytes: &[u8], needle: &[u8]) -> usize {
    bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap()
}

fn tag(bytes: &mut Vec<u8>, name: &[u8; 4], value: &[u8]) {
    bytes.extend(name);
    bytes.extend((value.len() as u16).to_le_bytes());
    bytes.extend(value);
}

// Single-function Metal 2.9 library with a reflection list following AIR.
fn library(air: &[u8], tail: &[u8], layer: Option<u8>, ext: Option<&[u8]>) -> Vec<u8> {
    let mut b = vec![0; 96];
    write(&mut b, 0, b"MTLB\x01\x80\x02\0\x09\0");
    tag(&mut b, b"NAME", b"vs\0");
    tag(&mut b, b"OFFT", &[0; 24]);
    tag(&mut b, b"MDSZ", &air.len().to_le_bytes());
    if let Some(layer) = layer {
        tag(&mut b, b"LAYR", &[layer]);
    }
    b.extend(b"ENDT");
    let record = b.len() - 92;
    u32s(&mut b, 88, &[1, record as u32]);
    let public = b.len() + ext.map_or(26, <[u8]>::len);
    let code = public + 8;
    let reflection = code + air.len();
    if let Some(ext) = ext {
        b.extend(ext);
    } else {
        let mut list = [0; 16];
        fields(&mut list, 0, &[reflection, tail.len()]);
        tag(&mut b, b"HSRP", &list);
        b.extend(b"ENDT");
    }
    b.extend(b"PUB!PRIV");
    b.extend(air);
    b.extend(tail);
    fields(
        &mut b,
        16,
        &[
            reflection + tail.len(),
            88,
            record,
            public,
            4,
            public + 4,
            4,
            code,
            air.len(),
        ],
    );
    b
}

const TEXT: usize = 32 + 72;
const VERTEX: usize = TEXT + 72;
const NOTE: usize = VERTEX + 2 * 80;
const COMMAND_END: usize = NOTE + 2 * 40;
const TABLE: usize = COMMAND_END.next_multiple_of(16) + 32;

fn image(libs: &[Vec<u8>]) -> Vec<u8> {
    image_with_command(libs, &[])
}

fn image_with_command(libs: &[Vec<u8>], extra: &[u8]) -> Vec<u8> {
    let end_commands = COMMAND_END + extra.len();
    let air = end_commands.next_multiple_of(16);
    let table = air + 32;
    let vertex = (table + libs.len() * 40).next_multiple_of(16);
    let start = vertex + 16;
    let mut b = vec![0; start];
    write(&mut b, vertex, &[0xde, 0xad, 0xbe, 0xef].repeat(4));
    fields(&mut b, air, &[table, libs.len()]);
    for (i, lib) in libs.iter().enumerate() {
        let row = table + i * 40;
        let at = b.len();
        b[row..row + 16].fill(i as u8 + 1);
        fields(&mut b, row + 16, &[at, lib.len()]);
        b[row + 32..row + 40].fill(0x55);
        b.extend(lib);
        b.resize(b.len().next_multiple_of(16), 0);
    }
    // mach_header_64, two LC_SEGMENT_64 commands and two LC_NOTE commands.
    let end = b.len();
    u32s(
        &mut b,
        0,
        &[
            0xfeedfacf,
            0,
            0,
            13,
            4 + u32::from(!extra.is_empty()),
            (end_commands - 32) as u32,
        ],
    );
    for (pos, name, off, size, sections) in [
        (32, b"__AIR_DATA".as_slice(), air, vertex - air, 0),
        (TEXT, b"__TEXT", vertex, end - vertex, 2),
    ] {
        u32s(&mut b, pos, &[0x19, 72 + sections * 80]);
        write(&mut b, pos + 8, name);
        fields(&mut b, pos + 24, &[off, size, off, size]);
        u32s(&mut b, pos + 64, &[sections]);
    }
    for (pos, name, off, size) in [
        (VERTEX, b"__vertex".as_slice(), vertex, 16),
        (VERTEX + 80, b"__metallib", start, end - start),
    ] {
        write(&mut b, pos, name);
        write(&mut b, pos + 16, b"__TEXT");
        fields(&mut b, pos + 32, &[off, size]);
        u32s(&mut b, pos + 48, &[off as u32, 4]);
    }
    for (pos, name, off) in [
        (NOTE, b"AIR_METALLIB", air),
        (NOTE + 40, b"AIR_PIPELINE", air + 16),
    ] {
        u32s(&mut b, pos, &[0x31, 40]);
        write(&mut b, pos + 8, name);
        fields(&mut b, pos + 24, &[off, 16]);
    }
    write(&mut b, COMMAND_END, extra);
    b
}

fn wrapped(slices: &[&[u8]]) -> Vec<u8> {
    let mut b = vec![0; (8 + 20 * slices.len()).next_multiple_of(16)];
    write(&mut b, 0, &0xcbfebabeu32.to_be_bytes());
    write(&mut b, 4, &(slices.len() as u32).to_be_bytes());
    for (i, s) in slices.iter().enumerate() {
        let pos = 8 + i * 20;
        let offset = b.len() as u32;
        write(&mut b, pos + 8, &offset.to_be_bytes());
        write(&mut b, pos + 12, &(s.len() as u32).to_be_bytes());
        write(&mut b, pos + 16, &4u32.to_be_bytes());
        b.extend(*s);
    }
    b
}

fn bitcode(pad: u8, len: usize) -> Vec<u8> {
    let mut b = vec![pad; len];
    write(&mut b, 0, b"BC\xc0\xde");
    b
}

fn fixtures(rust: &Trimmer, src: &Path, dst: &Path) -> Result<()> {
    let make_pair = |a: &[u8], b: &[u8]| {
        [
            library(a, b"REFLECTION_ONE!!", None, None),
            library(b, b"REFLECTION_TWO!!", Some(0x21), None),
        ]
    };
    let pair = make_pair(&bitcode(b'X', 512), &bitcode(b'Y', 1024));
    let raw = image(&pair);
    // Independent known answer checks every byte, including the 32/64-bit
    // Mach-O section offsets, HSRP relocation, tails, LAYR and the AIR stubs.
    let expected = image(&make_pair(&[0; 16], &[0; 16]));
    let fat = wrapped(&[&raw, &pair[0]]);
    // Golden hashes from the pinned ArchiveTrim._archive, for both input
    // layouts and the expected GPU image with two zeroed 16-byte stubs.
    for (bytes, want) in [
        (
            &raw,
            "75474bde251fa0df1df6cfa16ee1bc51ea1dd627a4213fb1239f6595ce4ad291",
        ),
        (
            &fat,
            "0d7fcd1065070a71870fc03e62111df918e5cea9888d62adf37c441ebf39adac",
        ),
        (
            &expected,
            "5ce19e259d292b650512d5669ecf5be56a130969baafa70f7dc891ddddee9b11",
        ),
    ] {
        let mut digest = String::new();
        for byte in Sha256::digest(bytes) {
            write!(&mut digest, "{byte:02x}")?;
        }
        ensure!(digest == want, "fixture differs from upstream: {digest}");
    }
    for bytes in [&raw, &fat] {
        fs::write(src, bytes)?;
        let (_, out) = rust.compact(src, dst)?;
        ensure!(
            out.len() + 1400 < bytes.len() && out == expected,
            "unexpected GPU image"
        );
    }
    let code = bitcode(b'A', 256);
    let tail = b"REFL_DATA_123456";
    let good = library(&code, tail, None, None);
    let valid = image(std::slice::from_ref(&good));
    let reject = |name: &str, b: &[u8]| -> Result<()> {
        fs::write(src, b)?;
        rust.reject(src, dst).with_context(|| name.to_string())
    };
    reject("too short", b"MTLB")?;
    reject(
        "bad container",
        &[b"CAFEBABE".as_slice(), &[0; 64]].concat(),
    )?;
    reject(
        "unknown slice",
        &wrapped(&[&valid, &good, &b"JUNK".repeat(16)]),
    )?;
    reject("duplicate GPU slice", &wrapped(&[&valid, &good, &valid]))?;
    let unknown = image_with_command(std::slice::from_ref(&good), &[2, 0, 0, 0, 8, 0, 0, 0]);
    reject("unknown command", &unknown)?;
    let mut bad = valid.clone();
    write(&mut bad, NOTE + 8, b"AIR_UNKNOWN\0");
    reject("unknown note", &bad)?;
    bad.clone_from(&valid);
    bad[VERTEX..VERTEX + 160].rotate_left(80);
    reject("swapped sections", &bad)?;
    let mtlb = locate(&valid, b"MTLB");
    bad.clone_from(&valid);
    bad[mtlb + 8] = 8;
    reject("wrong library version", &bad)?;
    let mut extra = library(&code, tail, Some(0), None);
    let layer = locate(&extra, b"LAYR");
    write(&mut extra, layer, b"ZZZZ");
    reject("unknown function tag", &image(&[extra]))?;
    let unknown_ext = b"ZZZZ\x01\0\0ENDT";
    reject(
        "unknown extension",
        &image(&[library(&code, tail, None, Some(unknown_ext))]),
    )?;
    // A wrapping list size would make the second list appear in bounds.
    let mut ext = Vec::new();
    let base = good.len() - tail.len() + 22;
    let mut list = [0; 16];
    fields(&mut list, 0, &[base, usize::MAX - 7]);
    tag(&mut ext, b"HSRP", &list);
    fields(&mut list, 0, &[base - 8, 24]);
    tag(&mut ext, b"HDYN", &list);
    ext.extend(b"ENDT");
    reject(
        "overflowing lists",
        &image(&[library(&code, tail, None, Some(&ext))]),
    )?;
    let mut pad = image(&[library(&bitcode(b'A', 257), b"T", None, None)]);
    *pad.last_mut().unwrap() = 1;
    reject("nonzero tail pad", &pad)?;
    for i in 0..9 {
        bad.clone_from(&valid);
        fields(&mut bad, mtlb + 16 + i * 8, &[usize::MAX]);
        reject(&format!("overflowing header field {i}"), &bad)?;
    }
    Ok(())
}

struct Random(u64);
impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as usize % limit
    }
    fn bytes(&mut self, min: usize, max: usize) -> Vec<u8> {
        let n = min + self.below(max - min);
        (0..n).map(|_| self.below(256) as u8).collect()
    }
    fn archive(&mut self, i: usize) -> Vec<u8> {
        let libs: Vec<_> = (0..=i % 8)
            .map(|_| {
                library(
                    &self.bytes(16, 16384),
                    &self.bytes(0, 128),
                    (!i.is_multiple_of(3)).then_some(1),
                    None,
                )
            })
            .collect();
        // Only permute table rows. Libraries retain their physical order.
        let mut raw = image(&libs);
        for j in (1..libs.len()).rev() {
            let k = self.below(j + 1);
            for n in 0..40 {
                raw.swap(TABLE + j * 40 + n, TABLE + k * 40 + n);
            }
        }
        if i.is_multiple_of(2) {
            raw
        } else {
            wrapped(&[&raw, &libs[0]])
        }
    }
}

fn collisions(rust: &Trimmer, src: &Path, dst: &Path) -> Result<()> {
    let bytes = fs::read(src)?;
    let fails = |from, to| rust.call(from, to).1.is_some();
    ensure!(fails(Some(src), Some(src)));
    symlink(src, dst)?;
    ensure!(fails(Some(src), Some(dst)) && fs::read_link(dst)? == src);
    fs::remove_file(dst)?;
    fs::write(dst, b"preserve")?;
    ensure!(fails(Some(src), Some(dst)));
    ensure!(fs::read(dst)? == b"preserve" && fs::read(src)? == bytes);
    fs::remove_file(dst)?;
    ensure!(fails(None, Some(dst)) && fails(Some(src), None));
    let pipe = src.with_extension("fifo");
    // SAFETY: The temporary CString lives for the duration of mkfifo.
    ensure!(unsafe { libc::mkfifo(path(&pipe).as_ptr(), 0o600) } == 0);
    rust.reject(&pipe, dst)?;
    let link = src.with_extension("link");
    symlink(src, &link)?;
    rust.reject(&link, dst)
}

fn median_us(values: &mut [Duration]) -> f64 {
    values.sort_unstable();
    let m = values.len() / 2;
    (values[m - 1] + values[m]).as_secs_f64() * 500_000.0
}

#[test]
#[ignore = "requires the pinned engine checkout, Apple clang and rustc"]
fn archive_parity() -> Result<()> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let cpu = env::var("FEO_CPU").unwrap_or_else(|_| "native".into());
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let reference = Trimmer::build(
        Command::new("clang")
            .args(["-O2", "-dynamiclib"])
            .arg(format!("-mcpu={cpu}"))
            .arg(repo.join("engine/dm/gfx/nvn/nvn_arch_trim.c")),
        &dir.join("reference.dylib"),
    )?;
    let rust = Trimmer::build(
        Command::new("rustc")
            .args([
                "--edition=2024",
                "--crate-type=cdylib",
                "-O",
                "-Cpanic=abort",
            ])
            .arg(format!("-Ctarget-cpu={cpu}"))
            .arg(repo.join("native/archive.rs")),
        &dir.join("rust.dylib"),
    )?;
    ensure!(
        reference.trim as usize != rust.trim as usize,
        "resolved the same symbol twice"
    );
    let src = dir.join("synthetic.mtl4a");
    let dst = dir.join("trim.tmp");
    fixtures(&rust, &src, &dst)?;
    let mut rng = Random(8012);
    let mut timings = [Vec::new(), Vec::new()];
    let implementations = [&reference, &rust];
    for i in 0..200 {
        let data = rng.archive(i);
        fs::write(&src, &data)?;
        let mut results = [Vec::new(), Vec::new()];
        for index in [i % 2, 1 - i % 2] {
            let (ns, out) = implementations[index].compact(&src, &dst)?;
            timings[index].push(ns);
            results[index] = out;
        }
        ensure!(
            results[0] == results[1] && fs::read(&src)? == data,
            "trim mismatch in trial {i}"
        );
        fs::write(&src, &data[..1 + rng.below(data.len() - 1)])?;
        for trim in implementations {
            trim.reject(&src, &dst)
                .with_context(|| format!("truncation {i}"))?;
        }
        let mut broken = data;
        let offset = locate(&broken, b"MDSZ") + 6;
        fields(&mut broken, offset, &[usize::MAX]);
        fs::write(&src, &broken)?;
        for trim in implementations {
            trim.reject(&src, &dst)
                .with_context(|| format!("record {i}"))?;
        }
    }
    fs::write(&src, rng.archive(199))?;
    collisions(&rust, &src, &dst)?;
    println!(
        "Metal cache checks passed: upstream fixtures, 200 paired trims, 200 rejected truncations, 200 rejected records, file and path checks"
    );
    println!(
        "Median trim including file creation (µs): C {:.2}, Rust {:.2}",
        median_us(&mut timings[0]),
        median_us(&mut timings[1])
    );
    Ok(())
}
