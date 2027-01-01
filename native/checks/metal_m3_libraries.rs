// SPDX-License-Identifier: MIT
//! Produce independent single-entry DMROMFS1 images with a range of offsets
//! and lengths. No payload contains compiled code or game material.
#[cfg(feo_port)]
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(feo_port)]
#[path = "../metal_m3_libraries.rs"]
mod metal_m3_libraries;
#[cfg(feo_port)]
#[path = "../metal_shader_map.rs"]
mod metal_shader_map;

#[cfg(feo_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(feo_port)]
#[path = "../metal_manifest.rs"]
mod metal_manifest;
#[cfg(feo_port)]
#[path = "../reflection.rs"]
mod reflection;

use std::{
    ffi::{CString, c_char},
    fs,
    path::PathBuf,
};

unsafe extern "C" {
    fn probe(root: *const c_char, round: i32);
}

fn image(start: usize, bytes: &[u8]) -> Vec<u8> {
    let name = b"shader.metallib";
    let mut output = b"DMROMFS1".to_vec();
    for word in [start + bytes.len(), 48 + name.len(), 2] {
        output.extend(word.to_le_bytes());
    }
    output.resize(start, 0);
    output.extend(bytes);
    for word in [1, 1, 0, start, bytes.len(), (name.len() << 32) | (1 << 48)] {
        output.extend(word.to_le_bytes());
    }
    output.extend(name);
    output
}

fn main() {
    let root = PathBuf::from(std::env::args_os().nth(1).unwrap());
    fs::create_dir_all(root.join("primary")).unwrap();
    for folder in ["b-synthetic", "보조/b-synthetic", "other/b-synthetic"] {
        let folder = root.join(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("inputs.tsv"), b"game\tsample\ninputs\ttest\n").unwrap();
    }
    let name = root.to_str().unwrap();
    let programs = format!(
        "0\tDM_NVN_SHMAP={name}/other.tsv\tDM_MSL_DIR={name}/other\n\
        1\tDM_NVN_SHMAP={name}/sib.tsv\tDM_MSL_DIR={name}/보조\n\
        2\tDM_NVN_SHMAP={name}/other.tsv\tDM_MSL_DIR={name}/보조\n\
        3\tDM_NVN_SHMAP={name}/other.tsv\tDM_MSL_DIR={name}/missing\n\
        4\tDM_NVN_SHMAP={name}/other.tsv\tDM_MSL_DIR={name}/other\n"
    );
    fs::write(root.join("programs.tsv"), programs).unwrap();
    fs::write(root.join("other.tsv"), b"0\t1\tcompute\tlast\n").unwrap();
    fs::write(
        root.join("cb_extent.tsv"),
        b"# chain b-synthetic inputs test\nother\t1:45\n",
    )
    .unwrap();
    let loose = root.join("primary/shader.metallib");
    let path = CString::new(root.as_os_str().as_encoded_bytes()).unwrap();
    for i in 0..256 {
        let kinds = ["vertex", "pixel", "mesh", "alternate", "custom"];
        let primary = kinds[i % kinds.len()];
        let sibling = kinds[(i / kinds.len()) % kinds.len()];
        fs::write(
            root.join("main.tsv"),
            format!("0\t0\t{primary}\tmain\n0\t0\t{primary}\tshared\n"),
        )
        .unwrap();
        let mut extra = format!("0\t0\t{sibling}\tshared\n");
        if i % 7 != 0 {
            extra.push_str(&format!(
                "0\t0\t{sibling}\tother\n0\t1\t{sibling}\tderived\n"
            ));
        }
        fs::write(root.join("sib.tsv"), extra).unwrap();
        let stamp = if i % 3 == 0 { "old" } else { "test" };
        fs::write(
            root.join("c1_full.tsv"),
            format!("# chain b-synthetic inputs {stamp}\nmain\n"),
        )
        .unwrap();
        let data: Vec<u8> = (0..1 + (i * 8191) % 32767).map(|j| (j ^ i) as u8).collect();
        fs::write(
            root.join("primary.img"),
            image(32 + (i * 499) % 16384, &data),
        )
        .unwrap();
        fs::write(
            root.join("보조.img"),
            image(16384, &data[1.min(data.len() - 1)..]),
        )
        .unwrap();
        fs::write(root.join("live-data"), &data).unwrap();
        fs::write(root.join("source.runtime.metal"), format!("synthetic {i}")).unwrap();
        if i % 3 == 0 {
            fs::write(&loose, [i as u8, 0x90]).unwrap();
        }
        unsafe { probe(path.as_ptr(), i as i32) };
        if i % 3 == 0 {
            fs::remove_file(&loose).unwrap();
        }
    }
}
