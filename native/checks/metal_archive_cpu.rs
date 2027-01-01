//! Synthetic archive comparison and optional warm-cache benchmark.
#[cfg(feo_port)]
#[path = "../metal_archive.rs"]
mod metal_archive;
#[cfg(feo_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(feo_port)]
#[path = "../metal_library.rs"]
mod metal_library;

use std::{
    ffi::{CString, c_char},
    fs,
    path::Path,
    time::Instant,
};

unsafe extern "C" {
    fn file_test(path: *const c_char, out: *mut u64, hint: i32) -> u64;
    fn scenario(
        dir: *const c_char,
        file: *const c_char,
        part: *const c_char,
        names: *const c_char,
        i: i32,
    );
}

fn put(data: &mut [u8], at: usize, x: u32) {
    data[at..at + 4].copy_from_slice(&x.to_le_bytes());
}

fn image(i: usize, sections: usize) -> Vec<u8> {
    let seg = 72 + 80 * sections;
    let mut data = vec![0; 32 + seg + 72 + 24 + 40 + 8];
    let size = data.len();
    for (at, value) in [
        (0, 0xfeed_facf),
        (12, 13),
        (16, 4),
        (20, (size - 40) as u32),
        (32, 25),
        (36, seg as u32),
        (96, sections as u32),
    ] {
        put(&mut data, at, value);
    }
    data[40..46].copy_from_slice(b"__TEXT");
    for j in 0..sections {
        let p = 104 + 80 * j;
        let section = [
            "__metallib",
            "__vertex",
            "__fragment",
            "__mesh",
            "__object",
            "__compute",
            "__other",
        ];
        let name = section[if i.is_multiple_of(7) {
            0
        } else {
            (j + i) % section.len()
        }];
        data[p..p + name.len()].copy_from_slice(name.as_bytes());
        put(
            &mut data,
            p + 40,
            if (j + i).is_multiple_of(11) { 0 } else { 7 },
        );
        put(&mut data, p + 48, (size - 8) as u32);
    }
    let p = 32 + seg;
    put(&mut data, p, 25);
    put(&mut data, p + 4, 72);
    put(&mut data, p + 40, 11);
    put(&mut data, p + 48, 41);
    let p = p + 72;
    put(&mut data, p, 50);
    put(&mut data, p + 4, 24);
    put(&mut data, p + 8, [0, 1, 1, 2, 7][i % 5]);
    put(&mut data, p + 12, [0, 0, 0, 0, 0, 1 << 16, u32::MAX][i % 7]);
    let p = p + 24;
    put(&mut data, p, 49);
    put(&mut data, p + 4, 40);
    data[p + 8..p + 20].copy_from_slice(b"AIR_PIPELINE");
    put(&mut data, p + 24, (size - 8) as u32);
    put(&mut data, p + 32, 8);
    data
}

fn universal(kind: u32, images: &[&[u8]]) -> Vec<u8> {
    let wide = kind == 0xcafe_babf;
    let stride = if wide { 32 } else { 20 };
    let mut data = vec![0; 8 + images.len() * stride];
    put(&mut data, 0, kind.swap_bytes());
    put(&mut data, 4, (images.len() as u32).swap_bytes());
    for (i, slice) in images.iter().enumerate() {
        let p = 16 + i * stride;
        let base = data.len();
        if wide {
            data[p..p + 8].copy_from_slice(&(base as u64).to_be_bytes());
            data[p + 8..p + 16].copy_from_slice(&(slice.len() as u64).to_be_bytes());
        } else {
            put(&mut data, p, (base as u32).swap_bytes());
            put(&mut data, p + 4, (slice.len() as u32).swap_bytes());
        }
        data.extend_from_slice(slice);
    }
    data
}

fn cpath(p: &Path) -> CString {
    CString::new(p.as_os_str().as_encoded_bytes()).unwrap()
}

fn test(file: &Path, bytes: &[u8]) {
    fs::write(file, bytes).unwrap();
    let path = cpath(file);
    let mut reads = [0u64; 130];
    let size = unsafe { file_test(path.as_ptr(), reads.as_mut_ptr(), 1) };
    assert_eq!(size, unsafe {
        file_test(path.as_ptr(), std::ptr::null_mut(), 0)
    });
    println!("image {size} {reads:?}");
}

fn sidecar(i: usize) -> Vec<u8> {
    let mut index = b"DMPSOIX2".to_vec();
    index[7] = b'0' + [1, 2, 3, 2, 3, 9][i % 6];
    index.extend_from_slice(&((i % 2) as u32).to_le_bytes());
    let count = i % 33;
    index.extend_from_slice(&(count as u32).to_le_bytes());
    for j in 0..count {
        index.extend_from_slice(&(((i + j) % 90) as u64).to_le_bytes());
    }
    match i % 8 {
        1 => index.truncate(i % 16),
        2 => index[8] = 2,
        3 => index[15] = 255,
        4 => index.push(7),
        _ => {}
    }
    index
}

fn run(root: &Path) {
    let runs = root.join("runs");
    fs::create_dir_all(&runs).unwrap();
    let file = runs.join("p31.mtl4a");
    let index = file.with_extension("keys");
    let low = root.join("compact_low.tsv");
    let compat = root.join("arch_compat.tsv");
    let dir = cpath(root);
    let name = cpath(&file);
    for (i, path) in [
        "GPU.mtl4a",
        "GPU-part-2-of-10.mtl4a",
        "GPU-part-10-of-10.mtl4a",
        "GPU-part-1-of-10.mtl4a",
        "GPU-prewarm-2.mtl4a",
        "GPU-prewarm-10.mtl4a",
        "GPU-prewarm-00.txt",
        "other.mtl4a",
        "runs/9-77.mtl4a",
        "runs/101.mtl4a",
        "runs/p2.mtl4a",
        "runs/3-100.mtl4a",
        "runs/003.trash",
    ]
    .iter()
    .enumerate()
    {
        fs::write(root.join(path), image(i, i + 1)).unwrap();
    }
    for i in 0..256 {
        let gpu = image(i, 1 + i % 82);
        let other = image(i + 1, 2 + i % 9);
        let mut lib = [0u8; 88];
        lib[0..4].copy_from_slice(b"MTLB");
        put(&mut lib, 16, 88);
        put(&mut lib, 24, 80);
        put(&mut lib, 32, 8);
        test(&file, &gpu);
        let fat = universal(0xcafe_babe, &[&gpu, &other]);
        let wide = universal(0xcafe_babf, &[&other, &gpu]);
        let metal = universal(0xcbfe_babe, &[&lib, &gpu]);
        for data in [&fat, &wide, &metal] {
            test(&file, data);
        }
        let mut malformed = [gpu, fat, wide, metal][i % 4].clone();
        let n = malformed.len();
        match i % 9 {
            0 => malformed.truncate(i % 87),
            1 => malformed[n - 16..n - 8].fill(255),
            2 => malformed[n - 40] ^= 0x40,
            3 => malformed[16..24].fill(255),
            4 => malformed[40..48].fill(0),
            5 => malformed[72..88].fill(255),
            6 => malformed[4..8].fill(255),
            7 => malformed[96..100].fill(255),
            _ => malformed[(i * 113) % n] ^= 0xff,
        }
        test(&file, &malformed);
        fs::write(&index, sidecar(i)).unwrap();
        let part = match i % 9 {
            0 => format!("{i}x-of-999"),
            1 => format!("{i}-of-０2"),
            2 => format!("{i}-of-1"),
            3 => format!("{i}-of-000"),
            4 => "01-of-999999999999999999999999".to_owned(),
            _ => format!("{i:03}-of-{:03}", (i * 11) % 256),
        };
        let part = CString::new(format!("GPU-part-{part}.mtl4a")).unwrap();
        let mut names = vec![
            format!("{i}.mtl4a"),
            format!("{i}-9999999999.mtl4a"),
            format!("{i}-1x.mtl4a"),
        ];
        for j in 0..i % 35 {
            let count = [0, 1, 7, 8, 63, 64, 511, 512, 1999, 2000][(i + j % 3) % 10];
            names.push(format!("{j}-{count}.mtl4a"));
        }
        let manifest = match i % 4 {
            0 => String::new(),
            1 => format!("{}\n", names.last().unwrap()),
            2 => format!("{}\n{}\n{}\n", names[0], names[1], names[0]),
            _ => String::from("stale.mtl4a\n"),
        };
        fs::write(&low, manifest).unwrap();
        fs::write(
            &compat,
            if i % 3 == 0 {
                "gpu\tGPU\nos\tfixture\nexisting\t9\n"
            } else {
                "gpu\tother\n"
            },
        )
        .unwrap();
        let names = CString::new(names.join(",")).unwrap();
        unsafe {
            scenario(
                dir.as_ptr(),
                name.as_ptr(),
                part.as_ptr(),
                names.as_ptr(),
                i as i32,
            )
        };
        println!(
            "written {:?} {:?} {:?}",
            fs::read(&index).unwrap(),
            fs::read(&compat).unwrap(),
            fs::read(&low).ok()
        );
    }
}

fn bench(root: &Path, side: &str) {
    let path = root.join("bench");
    let image = image(91, 81);
    fs::write(&path, universal(0xcafe_babf, &[&image, &image])).unwrap();
    let file = cpath(&path);
    let mut reads = [0u64; 130];
    let start = Instant::now();
    for _ in 0..5000 {
        assert!(unsafe { file_test(file.as_ptr(), reads.as_mut_ptr(), 0) } > 0);
        reads[128] = 0;
    }
    println!(
        "{side} synthetic warm-cache archive inspection {} ns/file",
        start.elapsed().as_nanos() / 5000
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = args.next().unwrap();
    let root = Path::new(&root);
    if let Some(side) = args.next() {
        bench(root, &side);
    } else {
        run(root);
    }
}
