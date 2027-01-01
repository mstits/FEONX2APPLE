// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Drive the staged compiler twice against the same shader-list rows and
//! synthetic responses. Compare counters, ordering, stamps, sidecars and data.
#[cfg(adapted)]
#[path = "../metal_m4_compiler.rs"]
mod compiler;
#[cfg(adapted)]
#[path = "../metal_library.rs"]
mod metal_library;
use std::{
    env,
    ffi::{CString, c_char},
    fs,
    path::PathBuf,
};

unsafe extern "C" {
    fn trial(i: i32, root: *const c_char, out: *mut u64);
}
fn main() {
    let dir = PathBuf::from(env::args_os().nth(1).unwrap()).join("files");
    let path = CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
    for i in 0..512i32 {
        fs::create_dir(&dir).unwrap();
        let mut first = String::from("# kind: test\n");
        let mut second = String::new();
        for j in 0..(i % 27 + 2) {
            let s = (i * 13 + j * 37) % 101;
            let prefix = match s % 17 {
                0 => "mesh",
                1 => "layer",
                2 => "pull",
                3 => "absent",
                4 => "λ",
                _ => "v",
            };
            let suffix = if s % 9 == 1 { "primitive" } else { "f" };
            // A missing-library stamp intentionally records the first file a
            // worker finds. Keep its identity deterministic in parallel trials.
            let v = if i % 9 == 0 && prefix == "absent" {
                1
            } else {
                s % 7
            };
            let line = format!("{prefix}{v}\t{suffix}{}\n", (s + j) % 11);
            if j % 4 == 0 {
                second.push_str(&line);
                second.push_str(&format!("{}\tmeta\n", line.trim_end()));
            }
            first.push_str(&line);
            if j % 5 == 3 {
                first.push_str("# cover:\nignored\tignored\n# kind: pairs\n")
            }
        }
        if i % 11 == 2 {
            first.push_str("# cover\nignored\tignored\n")
        }
        if i % 53 == 0 {
            first.clear();
            second.clear()
        }
        if i % 29 != 0 {
            fs::write(dir.join("shader_pairs.tsv"), first).unwrap()
        }
        if i % 7 != 0 {
            fs::write(dir.join("pso_pairs.tsv"), second).unwrap()
        }
        let mut counts = [0u64; 64];
        unsafe { trial(i, path.as_ptr(), counts.as_mut_ptr()) }
        assert_eq!(counts[1], counts[2] + counts[3] + counts[4] + counts[5]);
        let mut files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|p| {
                let p = p.unwrap();
                let name = p.file_name();
                let data = fs::read(p.path()).unwrap();
                (name, data)
            })
            .collect();
        files.sort();
        println!("{i} {counts:?} {files:?}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
