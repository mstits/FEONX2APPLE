//! Exercise the renderer's actual archive functions with synthetic snapshots.
//! No GPU, system shader compiler or game inputs are needed.
#[path = "../metal_archive.rs"]
mod metal_archive;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(feo_port)]
#[path = "../metal_m4_index.rs"]
mod metal_m4_index;
#[path = "../metal_manifest.rs"]
mod metal_manifest;

use std::{
    ffi::{CString, c_char},
    fs,
    path::Path,
};

unsafe extern "C" {
    fn check_descriptors();
    fn check_lookup(i: i32);
    fn check_snapshot(path: *const c_char, i: i32);
}

fn put(image: &mut [u8], at: usize, value: u32) {
    image[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn container(i: usize) -> Vec<u8> {
    // A synthetic MH_GPU_EXECUTE containing an AIR_PIPELINE note, one
    // section and a deployment target. Some deliberately fail inspection.
    let mut image = vec![0; 249];
    for (at, value) in [
        (0, 0xfeed_facf),
        (12, 13),
        (16, 3),
        (20, 216),
        (32, 25),
        (36, 152),
        (96, 1),
        (144, 1),
        (152, 248),
        (184, 50),
        (188, 24),
        (192, if i.is_multiple_of(11) { 2 } else { 1 }),
        (208, 49),
        (212, 40),
        (232, 248),
        (240, 1),
    ] {
        put(&mut image, at, value);
    }
    image[40..46].copy_from_slice(b"__TEXT");
    let section = [b"__vertex".as_slice(), b"__compute", b"__mesh"][i % 3];
    image[104..104 + section.len()].copy_from_slice(section);
    image[216..228].copy_from_slice(b"AIR_PIPELINE");
    if i.is_multiple_of(13) {
        image.truncate(64);
    }
    image
}

fn write(root: &Path, name: &str, i: usize) {
    let path = root.join(name);
    fs::write(&path, container(i)).unwrap();
    if !i.is_multiple_of(5) {
        let mut sidecar = b"DMPSOIX2".to_vec();
        sidecar[7] += (i % 2) as u8;
        sidecar.extend_from_slice(&u32::from(!i.is_multiple_of(7)).to_ne_bytes());
        sidecar.extend_from_slice(&2u32.to_ne_bytes());
        sidecar.extend_from_slice(&(i as u64 + 1).to_ne_bytes());
        sidecar.extend_from_slice(&1u64.to_ne_bytes());
        fs::write(path.with_extension("keys"), sidecar).unwrap();
    }
}

fn snapshot(root: &Path, i: usize) {
    fs::create_dir(root).unwrap();
    if i.is_multiple_of(4) {
        write(root, "testgpu.mtl4a", i);
    }
    let total = 2 + i % 5;
    if !i.is_multiple_of(3) {
        for n in 1..=total {
            if n == 1 && i.is_multiple_of(7) {
                continue;
            }
            write(root, &format!("testgpu-part-{n:02}-of-{total:02}.mtl4a"), i + n);
        }
        if i.is_multiple_of(11) {
            write(root, "testgpu-part-1-of-9.mtl4a", i);
        }
        if i.is_multiple_of(13) {
            write(root, "testgpu-part-bad.mtl4a", i);
        }
    }
    for n in 0..1 + i % 4 {
        write(root, &format!("testgpu-prewarm-{n}.mtl4a"), i + n);
    }
    write(root, "old.mtl4a", i);
    let path = CString::new(root.as_os_str().as_encoded_bytes()).unwrap();
    unsafe { check_snapshot(path.as_ptr(), i as i32) };
    assert!(!root.join("old.mtl4a").exists());
    assert!(!root.join("old.keys").exists());
    fs::remove_dir_all(root).unwrap();
}

fn main() {
    let root = std::env::args_os().nth(1).unwrap();
    let directory = Path::new(&root).join("snapshot");
    unsafe { check_descriptors() };
    for i in 0..2048 {
        unsafe { check_lookup(i) };
    }
    for i in 0..256 {
        snapshot(&directory, i);
    }
}
